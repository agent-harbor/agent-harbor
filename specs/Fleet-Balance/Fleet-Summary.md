---
status: Draft
last_updated: 2026-11-26
---

<!-- cspell:words underutilization AREQ AREQs sparkline sparklines fleetpulse Δsteal Δpsi Recalc Fritsch -->

# Fleet Summary

> **Status:** ◐ The WebUI fleet pulse and its dialog are implemented
> (`webui/app/src/components/fleet-pulse/`, 2026-11-24); the tray popup's
> presentation of this document is ☐ planned. Serves
> [FBAL-AREQ11](Fleet-Balance.md#fbal-areq11-the-fleet-summary-is-specified-once-and-governs-the-tray-popup-and-the-webui),
> [FBAL-AREQ1](Fleet-Balance.md#fbal-areq1-the-balance-of-inference-compute-and-backlog-is-measured-and-shown)
> and [FBAL-AREQ2](Fleet-Balance.md#fbal-areq2-the-tray-icon-opens-a-fleet-popup);
> ☐ amended (proposed 2026-11-24; operator answers of 2026-11-25 recorded in
> [Operator-Capacity.md](Operator-Capacity.md)) for
> [FBAL-AREQ12](Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity):
> four capacities. The dialog's layout is settled (the operator,
> 2026-11-25, [§ The dialog](#the-dialog)) and implemented in the WebUI the
> same day; the CPU tile as a time series is accepted (2026-11-25). The tray
> popup's presentation is ☐ being built (STL-M12 to STL-M14). No server
> computes the balance or the operator supply yet (G2, G3, G7, G8), so
> production shows their designed unavailable states.
> Part of the [Fleet Balance](Fleet-Balance.md) suite. The WebUI presentation
> is implemented against the data the server serves today; every read below
> marked **gap** shows its designed unavailable state until the server adds it.

## Design status for implementers

_As of 2026-11-26. Kept current: every operator decision about the fleet
summary updates this table the same day, with a line in the log below it._
Two presentations are built from this document: the WebUI fleet pulse
(implemented) and the tray popup ([Fleet-Popup.md](Fleet-Popup.md), being
implemented in the Slint Background Process, STL-M12 to STL-M14). **Settled**
means safe to build now: the content, numbers and rules hold whatever the
visual design becomes. **Moving** means do not build yet: the operator is
still deciding, or has superseded it. "Proposed" in the spec column means the
owning spec still awaits the operator's approval, but no open design question
touches the part named here.

| Area                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Status                                                                                                                                                                                                                                                                                                                                                     | Where                                                                                                                                                                                                                     | What the tray popup does                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Purpose: the six questions, who opens the popup and when, the constraints                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | **Settled** (2026-11-25)                                                                                                                                                                                                                                                                                                                                   | [§ What the summary is for](#what-the-summary-is-for)                                                                                                                                                                     | Judge every section against the six questions.                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Window, opening and closing, anchoring, platform behaviour, footprint, the daemon asleep                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | **Settled** (approved 2026-11-18)                                                                                                                                                                                                                                                                                                                          | [Fleet-Popup.md → Opening and closing](Fleet-Popup.md#opening-and-closing), [Window](Fleet-Popup.md#window), [When the daemon is asleep](Fleet-Popup.md#when-the-daemon-is-asleep), [Footprint](Fleet-Popup.md#footprint) | Build as written: 360 px, borderless, up to 560 px tall.                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Size changes: when content opens, closes or changes, the dialog and the popup resize smoothly with one edge fixed: the dialog's top (it grows downward), the popup's edge docked to the tray (a bottom taskbar: it grows upward; a top bar: downward), the base duration at the ease-out curve, instant with motion off, interruptible, stopping at the height cap or the work area and scrolling past it                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | **Settled** (the operator, 2026-11-26)                                                                                                                                                                                                                                                                                                                     | [§ The tree of details → Size changes](#the-tree-of-details), [Fleet-Popup.md → Window](Fleet-Popup.md#window), [Design-System.md → Motion](../Design-System/Design-System.md#motion)                                     | Keep the docked edge fixed and animate the other as the content's height changes (200 ms × `ui.motionSpeed`, ease-out; instant under `ui.motion` off or the OS's reduced motion), up to 560 px or the work area; see the implementer notes in Fleet-Popup.md → Window.                                                                                                                                                                                                                 |
| **The popup's and the dialog's layout**: header; the three indicators; the bottleneck sentence and what would help; capacity now; going to waste; what changed (the app only)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | **Settled** (the operator, 2026-11-25)                                                                                                                                                                                                                                                                                                                     | [§ The dialog](#the-dialog), [§ Tray presentation](#tray-presentation)                                                                                                                                                    | Build the tray's version: header, three 24 px indicator plots of the hour, the bottleneck sentence, two remedies, the four capacity rows without trends, the first line of the Going to waste list (_amended 2026-11-26_: a perishable entry, else an away-hours entry), the footer.                                                                                                                                                                                                   |
| The indicators: sessions working and waiting with the response time, the burn against its target, the CPU's three loads with the executors' status; a click opens the app's dialog with that indicator in focus                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | **Settled** (2026-11-25)                                                                                                                                                                                                                                                                                                                                   | [§ The dialog](#the-dialog) (Indicators), [§ Fleet CPU over time](#fleet-cpu-over-time)                                                                                                                                   | Build them from A1, A4, A5, G4 and G6; the link `agent-harbor://fleet?focus=<sessions                                                                                                                                                                                                                                                                                                                                                                                                  |
| The bottleneck sentence: "The current bottleneck is … : n sessions can run; m could without it.", balanced, nothing can run, unknown, not measured                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | **Settled** (2026-11-25)                                                                                                                                                                                                                                                                                                                                   | [§ Balance](#balance)                                                                                                                                                                                                     | Use these exact wordings (`bottleneckSentence`); without G2, "The current bottleneck is not measured yet." and the gap's need.                                                                                                                                                                                                                                                                                                                                                         |
| Remedies: the summary line "<outcome> by <action>" per kind, `href`, `runs_inline`, the ranking, two in the tray                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | **Settled** (2026-11-25; Remedies.md proposed)                                                                                                                                                                                                                                                                                                             | [Remedies.md → The summary line](Remedies.md#the-summary-line), [§ Remedies](#remedies)                                                                                                                                   | Show the server's `summary` as given; the fixtures carry the copy.                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Capacity now: you, accounts, machines, ready work as bars on one scale with the throughput rule; a row opens the drill-down; without the balance, what each reports today                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | **Settled** (2026-11-25)                                                                                                                                                                                                                                                                                                                                   | [§ The dialog](#the-dialog) (Capacity now)                                                                                                                                                                                | Build the rows without trends; a row opens `agent-harbor://fleet/capacity/factor:<factor>` (_amended 2026-11-26_, the tree's path form; ☐ not yet handled by the app).                                                                                                                                                                                                                                                                                                                 |
| Going to waste: perishable surplus and other pools in deficit; the away hours' unused machine capacity and inference quota, per night, after the perishable entries                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | **Settled**; the away entries **Settled** as content (the operator, 2026-11-26: "what truly was wasted was the CPU capacity for example"; Away-Hours.md proposed)                                                                                                                                                                                          | [§ Balance](#balance), [§ The dialog](#the-dialog), [Away-Hours.md → Going to waste](Away-Hours.md#going-to-waste)                                                                                                        | Show the list's first line: the first perishable entry, else the first away entry from the snapshot's `away_waste` ("Machine capacity unused while you're away, about 45 session-hours a night").                                                                                                                                                                                                                                                                                      |
| What changed: the bottleneck's last changes, each held 15 minutes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | **Settled** (2026-11-25), the app only                                                                                                                                                                                                                                                                                                                     | [§ The dialog](#the-dialog)                                                                                                                                                                                               | Nothing in the popup.                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Data sources A1 to A5 and gaps G1 to G9: endpoints, request parameters and response shapes, including G4's `…/executors/cpu/history`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | **Settled**                                                                                                                                                                                                                                                                                                                                                | [§ Data sources and gaps](#data-sources-and-gaps), [fixtures](fixtures/README.md)                                                                                                                                         | Read every source at its specified path in every build; render the fixtures' scenarios.                                                                                                                                                                                                                                                                                                                                                                                                |
| Unavailable states: `404`/`405`/`501`, `401`/`403` or a body without the shape is that read's gap; no invented number, estimate or zero; the state names what is missing                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | **Settled**                                                                                                                                                                                                                                                                                                                                                | [§ Data sources and gaps](#data-sources-and-gaps), [Design principles](#design-principles) 4                                                                                                                              | Build now: today's servers serve A1 to A5 only.                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Vital signs: working and waiting sessions, burn rate and target, the burn grade (the tray classifier's thresholds), breadth and `degraded`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | **Settled**                                                                                                                                                                                                                                                                                                                                                | [§ Vital signs](#vital-signs)                                                                                                                                                                                             | Build the header line in words, as the tooltip gives it.                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Operator response latency: the median answer time over 24 h, the longest wait until G6 is served                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | **Settled** (Operator-Capacity.md proposed)                                                                                                                                                                                                                                                                                                                | [§ Operator response latency](#operator-response-latency)                                                                                                                                                                 | "answer 4m", else "longest wait 12m"; never derive answer times from items that disappear.                                                                                                                                                                                                                                                                                                                                                                                             |
| Operator capacity: the signals, presence, the verdict and privacy                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | **Settled** (Operator-Capacity.md proposed)                                                                                                                                                                                                                                                                                                                | [Operator-Capacity.md](Operator-Capacity.md)                                                                                                                                                                              | Read G6 to G8 as specified; attention data only from the operator's own daemon.                                                                                                                                                                                                                                                                                                                                                                                                        |
| The balance's content: four supplies in sustainable sessions, the binding state, throughput, deficit, other pools, perishable surplus                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | **Settled** (Balance-Model.md proposed)                                                                                                                                                                                                                                                                                                                    | [§ Balance](#balance), [Balance-Model.md](Balance-Model.md)                                                                                                                                                               | Read G2; show its unavailable state.                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Losses per factor and their names                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | **Settled**                                                                                                                                                                                                                                                                                                                                                | [§ Losses](#losses)                                                                                                                                                                                                       | Nothing in the popup: drill-down content.                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| CPU semantics: per-executor load = util + pressure; overload by PSI, load per core or steal; the 75 % ideal                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | **Settled**                                                                                                                                                                                                                                                                                                                                                | [§ Fleet CPU profile](#fleet-cpu-profile) (Per executor, Overloaded)                                                                                                                                                      | Use these for every CPU number.                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| The CPU tile: the average load at one side, the machines at the other (a green count when all are online, else a red offline count after a dashed circle), the three loads as lines against the ideal; in the dialog the count is in the secondary text colour while all are online and red while any is offline, the average takes the warning or error colour, the lines keep their own colours, the area's scale grows to the window's highest load and the tile's to the highest average (or the ideal) with headroom, a highest load above it leaving the plot, marked along the top                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | **Settled** (accepted by the operator, 2026-11-25); the dialog's count rule, line colours and scale **Settled** (design iteration passed round 3, 2026-11-25; reviews ≥ 8/10)                                                                                                                                                                              | [§ Fleet CPU over time](#fleet-cpu-over-time), [§ The top row](#the-top-row)                                                                                                                                              | The popup's CPU indicator uses the same encoding.                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Drill-downs: each factor opens the app on its drill-down                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | **Settled**                                                                                                                                                                                                                                                                                                                                                | [§ Drill-downs](#drill-downs)                                                                                                                                                                                             | The plots stay in the app.                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Motion: no animation for its own sake; every transition and scroll follows `ui.motion` (System, On, Off) and `ui.motionSpeed`, the OS reduce-motion setting where `ui.motion` is System                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | **Settled** (the operator, 2026-11-25: motion settings apply to all surfaces, the tray included)                                                                                                                                                                                                                                                           | [§ Updates in real time](#updates-in-real-time), [Design-System.md → Motion](../Design-System/Design-System.md)                                                                                                           | Follow `ui.motion` and `ui.motionSpeed` from the account's settings; the OS's reduce-motion where unset or System.                                                                                                                                                                                                                                                                                                                                                                     |
| Updates in real time: stepwise redraw at the data's cadence, pause while hidden                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | **Settled**                                                                                                                                                                                                                                                                                                                                                | [§ Updates in real time](#updates-in-real-time)                                                                                                                                                                           | Redraw per frame; nothing while hidden.                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Chart rendering: anti-aliased paths, monotone curves for rates, step lines for counts, 1 px rules on whole device pixels; no device-pixel sizing (vector)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | **Settled** (2026-11-25)                                                                                                                                                                                                                                                                                                                                   | [§ Charts](#charts)                                                                                                                                                                                                       | Draw the same way in Slint: anti-aliased paths, rules snapped to device pixels.                                                                                                                                                                                                                                                                                                                                                                                                        |
| Accessibility: never colour alone, never dollars, names that carry the values                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | **Settled**                                                                                                                                                                                                                                                                                                                                                | [§ Accessibility](#accessibility)                                                                                                                                                                                         | Build as written.                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Metrics for Prometheus and Grafana                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | **Settled** (Fleet-Observability.md planned)                                                                                                                                                                                                                                                                                                               | [Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics)                                                                                                                   | Nothing in the popup.                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| The CPU indicator's two views and its dot pager: over time, or each machine now (sorted bars, hover or arrows for hostname, load, busy, pressure, cores); `ui.fleet.cpuView`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | **Settled** (the operator, 2026-11-25)                                                                                                                                                                                                                                                                                                                     | [§ The dialog](#the-dialog) (Indicators)                                                                                                                                                                                  | The popup shows the over-time view only (no pager at its size).                                                                                                                                                                                                                                                                                                                                                                                                                        |
| The first screen: the indicators, the bottleneck and what would help, the "You" numbers (your answers, resolved without you, median answer, active time over the activity span); the rest in three groups opened on demand (your activity, capacity and waste, what changed)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | **Settled** (the operator, 2026-11-25)                                                                                                                                                                                                                                                                                                                     | [§ The dialog](#the-dialog)                                                                                                                                                                                               | The popup's layout stays the tray presentation's; it shows no "You" numbers and no activity (the app has them).                                                                                                                                                                                                                                                                                                                                                                        |
| The operator's activity (24h, 7d by default, 30d) and numbers: active time, typed or dictated, words read, your answers, resolved without you, median answer, policies codified                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | **Settled** (the operator, 2026-11-25)                                                                                                                                                                                                                                                                                                                     | [§ The operator's numbers](#the-operators-numbers)                                                                                                                                                                        | Nothing in the popup.                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Near the practical limit: the operator binds, resolved without you ≥ 80 % over ≥ 20 answers, active time ≥ 25 h a week, and the reasonable remedies are exhausted (no applicable remedy of another kind, no unaddressed steering-reduction remedy); three states, `normal`, `remedies-left` and `near-practical-limit`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | **Settled** (the operator, 2026-11-25; the fourth condition and `remedies-left` by the operator's framework message, 2026-11-25, [FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted))                                                                                          | [Remedies.md → Near the practical limit](Remedies.md#near-the-practical-limit)                                                                                                                                            | At `near-practical-limit`, show the reassuring sentence instead of the bottleneck sentence and "Nothing to do: this is a healthy load." in place of the remedies; at `remedies-left`, keep the bottleneck sentence, drop `backlog.unblock`, list the rest under "What's left before the practical limit" with the first highlighted. Read the state from the snapshot's `operator.near_limit`; until it is served, compute it from G7, G8 and the offered remedies (`practicalLimit`). |
| Inference acquisition open or capped: the snapshot's `inference.acquisition` (`open` or `capped`, with the reason); while capped, the bottleneck sentence ends "Inference is at the workspace's limit." and only its free remedies are offered                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | **Settled** (the operator's framework message, 2026-11-25, [FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted); the wording by the operator, 2026-11-25; Inference-Remedies.md proposed)                                                                                       | [Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped)                                                                                                                    | Append "Inference is at the workspace's limit." to the bottleneck sentence when `inference.acquisition` is `capped` and inference is among the bottleneck; list only the remedies the server offers.                                                                                                                                                                                                                                                                                   |
| The capacity words: **You**, **Inference**, **Machines**, **Ready work** in headers, labels and titles; "inference" in the bottleneck sentence, "inference capacity" in other sentences; two capacities at once "could without them"                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | **Settled** (the operator, 2026-11-25: "I think accounts is a bit unclear. Inference capacity or just inference (or something similarly unambiguous) would be better")                                                                                                                                                                                     | [§ Balance](#balance), [§ The dialog](#the-dialog) (Words)                                                                                                                                                                | Name the inference capacity "Inference" in the capacity rows and "inference" in the sentence; never "Accounts" for the capacity.                                                                                                                                                                                                                                                                                                                                                       |
| Release remedies (`release.*`): never among the remedies or under "What's left before the practical limit"; their own line under "Going to waste" below the remedies, in every state, the near-practical-limit state included                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | **Settled** (the operator, 2026-11-25: "Own 'Going to waste' line")                                                                                                                                                                                                                                                                                        | [§ Remedies](#remedies), [Remedies.md → Near the practical limit](Remedies.md#near-the-practical-limit)                                                                                                                   | Show a `release.*` remedy on its own "Going to waste" line under the two remedies (or under "Nothing to do"), not as one of the two.                                                                                                                                                                                                                                                                                                                                                   |
| The dialog as a tree of details: the root (indicators, bottleneck and remedies, the six "You" numbers, Capacity and waste, What changed), one open node per level, areas below their rows, an indicator's area in place of "You", the trail and Collapse all, Escape, three levels at most, `agent-harbor://fleet/<path>`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | **Settled** (the operator, 2026-11-25); Escape at the dialog's level (not from a modal above it), the focus and scrolling rules (the opener row below a flush trail) and "came from this tile" **Settled** (design iteration passed round 3, 2026-11-25; reviews ≥ 8/10)                                                                                   | [§ The tree of details](#the-tree-of-details)                                                                                                                                                                             | Show the root only (its tray presentation); a node opens the app's dialog at its path through `agent-harbor://fleet/<path>` (☐ the app's handling is built with the tray).                                                                                                                                                                                                                                                                                                             |
| The dialog's visual design, rounds 1 to 3: one disclosure chevron per node, at the right of every row (turning down when open, an arrow for remedies), the open row's selected fill, root rows as one fill surface with a live one-line summary of the waste and of the bottleneck's last change (never the verdict), nested areas as fill steps, one column grid and one bar scale in the commits area, a legend row under every tile naming each line and rule, the sessions' tile in 5-minute steps, the CPU lines in their own colours, the CPU pager in the tile's axis row, legends above the plots, empty or flat charts replaced by one line, status colours on values (▼ warning, the machines count, toned loads), one word for unused capacity, no routes or ids in user text, the Nothing-to-do check, proportional figures for lone numbers, one duration format, compact counts, shorter blurbs; one CPU measure (load) on one uncapped scale in Machines, one list for the waste row and its section, one time form in What changed (the 24-hour clock), the capacities' key above their bars, even answer-time ticks, zero above the axis, targets over the lines, one line for the unreported You numbers; the polish after round 3: the off-scale highest load as upright ticks, no ideal on an empty CPU plot, a visible baseline and grid lines, "0" at every floor, a machine's own plot in load, faint ideals in small multiples, the away remedy's figure in parentheses, one "yet" per screen, one waste wording | **Settled** (design iteration passed round 3, 2026-11-25; reviews ≥ 8/10); away hours count as waste (the operator, 2026-11-26, see the log)                                                                                                                                                                                                               | [§ The tree of details](#the-tree-of-details), [§ The dialog](#the-dialog)                                                                                                                                                | Do not copy these visuals into the popup yet; the content rules above stand.                                                                                                                                                                                                                                                                                                                                                                                                           |
| The detail reads G10 to G13 (tokens per model with the API-rate equivalent, sessions per project and agent, the answer-time histogram, git activity)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | **Settled** as payloads; G10 **settled** on the proxy's existing token and list-price families (2026-11-26), its `billing` from the account (how the join is exported is open); G11 to G13 **proposed** as metric names (to reconcile with the metrics session)                                                                                            | [§ Data sources and gaps](#data-sources-and-gaps), [fixtures](fixtures/README.md)                                                                                                                                         | Nothing in the popup: they are the app's details.                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Money: "Your subscriptions saved $X vs API rates" (API-rate equivalent of subscription-served tokens less the subscriptions' prorated cost), both figures under it, each model's API-rate equivalent                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | **Settled** (the operator, 2026-11-25)                                                                                                                                                                                                                                                                                                                     | [§ The tree of details](#the-tree-of-details) (Money)                                                                                                                                                                     | Show the saving as one line under the header ("Subscriptions saved $15.7k this week") when G10 and a recorded price are served; nothing else in money.                                                                                                                                                                                                                                                                                                                                 |
| The root's layout: the three indicators side by side (32 px charts, the CPU pager), You (four numbers), the verdict above the fold at 600 px tall and down to 400 px wide, a tile click highlighting without opening                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | **Settled** as content (the operator, 2026-11-25); the visual layout **Settled** (design iteration passed round 3, 2026-11-25; reviews ≥ 8/10)                                                                                                                                                                                                             | [§ The tree of details](#the-tree-of-details) (The root, The fold)                                                                                                                                                        | Keep the verdict in the first screen of the popup; the popup's own order stays its tray presentation's.                                                                                                                                                                                                                                                                                                                                                                                |
| The per-machine CPU profile (one point per executor, sorted)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | **Settled**, the app's compute drill-down only                                                                                                                                                                                                                                                                                                             | [§ Fleet CPU profile](#fleet-cpu-profile)                                                                                                                                                                                 | Do not build in the popup.                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| The balance square, its factor rows, the three factor bars of 2026-11-18, the header's burn sparkline, the fleet rows as a section                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | **Superseded** (2026-11-25); the square is removed from the code                                                                                                                                                                                                                                                                                           | [§ The balance square](#the-balance-square), [§ The dialog](#the-dialog) (Dropped)                                                                                                                                        | Do not build.                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| The WebUI strip's tiles and + New                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | **Settled**, WebUI only                                                                                                                                                                                                                                                                                                                                    | [§ The top row](#the-top-row)                                                                                                                                                                                             | Not part of the popup.                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Away hours: the `operator.away_work` remedy, offered on the `away-capacity-unused` evidence only (unused compute or inference during away windows over 7 days); its line "Use the hours you're away by … (about 60 session-hours a night)", the evidence capped by the fleet's observed peak concurrency and given per night; accepting opens a Manager conversation and goes to `/c/<id>`; listed first at `remedies-left`, and while it is open the fleet is not at the limit; its evidence carries `inference_acquisition` and `inference_shortfall`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | **Settled** for the presentations (2026-11-25; the amendments by the operator's framework message, 2026-11-25, [FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted); the cap and the per-night phrasing by the operator, 2026-11-25: "Cap + per night"; Away-Hours.md proposed) | [§ Remedies](#remedies), [Away-Hours.md](Away-Hours.md#the-remedy-operatoraway_work)                                                                                                                                      | Show the server's `summary`; on activation accept it and open the app on the conversation (`agent-harbor://` link to `/c/<id>`, ☐ not yet handled by the app). The request to the manager (rendered by the server) may suggest a subscription; the popup shows none of it.                                                                                                                                                                                                             |

**Log.**

- 2026-11-25: the table created. The operator released the popup's and the
  dialog's visualization requirements; the CPU indicator became a time
  series of the average, highest and lowest load.
- 2026-11-25: the operator accepted the CPU tile ("I like the new CPU
  indicators, so you can consider them accepted with the red/green way of
  displaying the fleet counts and the CPU percentage on the other side").
- 2026-11-25: the operator chose the dialog's layout: the indicators in
  detail at the top, the bottleneck sentence ("the current bottleneck is
  …"), remedies phrased as outcomes, then the capacities, the waste and what
  changed. The balance square, its factor rows and the fleet rows are
  superseded; the tray follows the same layout at its size.
- 2026-11-25: motion settings apply to every surface, the tray included
  (`ui.motion`, `ui.motionSpeed`, the OS's reduce-motion as the fallback).
- 2026-11-25: chart rendering settled: monotone curves for rates, rules on
  whole device pixels, no device-pixel sizing for SVG.
- 2026-11-25: the CPU indicator in the dialog gains a second view, each
  machine now as sorted bars with a hover readout, chosen by a dot pager
  (`ui.fleet.cpuView`); the operator's activity and numbers join the dialog,
  7 days by default, "Resolved without you" among them, "autonomy gained"
  dropped; the first screen stays light and the rest opens on demand.
- 2026-11-25: the dialog becomes a tree of details (the operator: "the
  whole UI can be considered like a tree of expanding details"); the
  indicators' details take the place of the "You" numbers; commits and
  lines changed join them; G10 to G13 specify the detail reads; the tray
  shows the root and links into the tree.
- 2026-11-25: the root reordered (the operator: "I was imaging the 3 of
  them sitting side by side. We really need to make sure that the verdict
  is above the fold"), with a fold check; money settled as the
  subscriptions' saving vs API rates.
- 2026-11-25: the away-hours remedy follows [Away-Hours.md](Away-Hours.md)
  (`operator.away_work`, the evidence `away-capacity-unused`).
- 2026-11-25: near the practical limit, the verdict reassures and no remedy
  asks for answers (the operator: "we can say something reassuring that the
  fleet is already operating near what's practically possible").
- 2026-11-25: the objective and the end state, settled by the operator's
  framework message
  ([FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):
  the reassurance needs the reasonable remedies exhausted as well; with
  some left (`remedies-left`), the bottleneck stands and they are listed
  under "What's left before the practical limit", the away-hours remedy
  first; while acquisition is capped, inference is named "inference, at the
  workspace's limit" and only its free remedies are offered.
- 2026-11-25: design iteration round 1 of the WebUI dialog (after the
  round-0 design review): every node shows a disclosure chevron and an open
  state, remedies an arrow; root rows carry a live summary and open as one
  surface with their area; nested areas are fill steps; Escape is handled
  at the dialog's level and closes the deepest node first; a tile click
  focuses the tile's Details and its highlight is transient; opened areas
  and deep links scroll into view below the trail; the capacity words (You,
  Accounts, Machines, Ready work) and "machines" everywhere; targets dashed,
  ideals solid; ▼ in the warning colour; one duration format; compact
  counts. Marked moving until the round's review; the capped verdict's
  wording and the `release.*` placement await the operator.
- 2026-11-25: the operator answered the three pending questions: the
  capacity **Accounts** is named **Inference** ("I think accounts is a bit
  unclear. Inference capacity or just inference (or something similarly
  unambiguous) would be better"), and the capped verdict ends "Inference is
  at the workspace's limit."; a `release.*` remedy has its own "Going to
  waste" line in every state ("Own 'Going to waste' line"); the away-hours
  evidence is capped by the fleet's observed peak concurrency and phrased
  per night ("Cap + per night"). All three settled.
- 2026-11-25: design iteration round 2 of the WebUI dialog (after the
  round-1 review): the CPU lines keep their own colours with a legend that
  matches them and a scale that grows to the hour's highest; a legend row
  under every tile, the CPU pager in its axis row; the sessions' tile in
  5-minute steps; the root rows summarize the waste and the bottleneck's
  last change instead of repeating the verdict, as one fill with the
  chevron at the right; the subtitle and the CPU tile count the machines
  from one read, neutral unless some are offline; one word for unused
  capacity, no routes or gap ids in user text; the trail flush with the
  scroll edge and the opener row scrolled below it; Escape left to a modal
  above the dialog. Marked moving until the round's review.
- 2026-11-25: design iteration round 3 of the WebUI dialog (after the
  round-2 review): Machines plots one measure, the load (busy share plus
  pressure), in the Fleet CPU table's order and tones on the area's
  uncapped scale, and the balance history's executor samples carry the
  pressure; the Capacity and waste row and its Going to waste section come
  from one list, the macOS pool line moves up with the capacities and their
  key above the bars; What changed writes one time form (24-hour, "since
  09:12 (3h ago)", "your answers joined at 13:40"); the tile's CPU scale
  keeps the average and the ideal readable, a highest load above it marked
  along the top; even ticks on your answer time, zero above the axis,
  targets drawn over the lines; the unreported You numbers as one line;
  remedies and summaries wrap with `text-wrap: pretty`; an opened area
  scrolls its opener row below the trail; Escape answers only while the
  dialog is the top-most modal. Marked moving until the round's review.
- 2026-11-25: the dialog's design iteration passed round 3 (both
  independent reviews 8/10, every area ≥ 8); the dialog's visual layout
  rows are **Settled**, so the tray can build from them. The round's minor
  notes are fixed: the CPU tile's off-scale highest load is a row of
  upright ticks in its own colour (the lowest line's dashes no longer read
  twice), an empty CPU plot draws no ideal, the plots' baseline and
  grid lines are visible in every theme and every floor reads "0", a
  machine's own plot (Fleet CPU › a machine) plots its load like
  Machines, small multiples draw their ideal faint under the series, the
  away remedy reads "… plan for them (about N session-hours a night)" on
  one line, the gap state says "yet" once and lists its needs in one form,
  "Your answers" says "no answers in the last 24h" rather than nothing,
  and the waste row and its section say "Nothing is going to waste". The
  stand-ins share one clock (11:00 UTC), the near-limit fleet rents
  nothing (five machines; six with rent-01 idling) and the simulated
  compute counts the CPU of sessions waiting for input. **Open question
  (operator):** whether unused away hours count as waste; today the
  Going to waste list holds perishable surplus only, so the capped
  scenario shows "Nothing is going to waste" right under the away remedy's
  per-night figure. (Resolved 2026-11-26, below.)
- 2026-11-25: the away-hours remedy, `operator.away_work`: offered when
  compute or inference went unused while the operator was away, whatever
  policies exist; it asks the fleet manager to set up away-hours work (the
  operator: "as long as this works, the remedy won't be suggested again
  (because it measures only the evidence of underutilization)").
- 2026-11-26: the away evidence counts compute unused from the executors'
  measured CPU (the operator: "we measure CPU usage on executors, not
  session slots. I thought this is already well explained in the economic
  model"): `U_C` is the measured spare of
  [Balance-Model.md → Compute supply](Balance-Model.md#compute-supply-c)
  (the history sample's new `spare_compute`), capped by what the observed
  peak leaves beside the sessions working, and no longer subtracts sessions
  waiting on the operator as held slots
  ([Away-Hours.md → Per sample](Away-Hours.md#per-sample)). This closes the
  question of whether a session waiting on the operator uses its executor's
  capacity: its CPU is measured, and its idle cores count as spare. The
  stand-in's per-night figures rise accordingly (the `remedies-left`
  fleet's "about 185 session-hours a night", 10 more).
- 2026-11-26: unused away hours count as waste. The operator (verbatim):
  "well, what truly was wasted was the CPU capacity for example. The
  things that triggered the suggestion of the remedy in the first place."
  While the away evidence holds, each resource whose unused share raised it is
  a Going to waste entry in its own terms, per night and capped by the
  observed peak: "Machine capacity unused while you're away, about 45
  session-hours a night", "Inference quota unused while you're away, …",
  from the snapshot's new `away_waste`
  ([Away-Hours.md → Going to waste](Away-Hours.md#going-to-waste)). They
  follow the perishable entries (quota lost within the day and idle rented
  machines come first), so the tray's one line shows an away entry only
  when nothing is perishable. The remedy stays the action; its figure is
  the work both resources could add, and when that is under the minimum it
  carries no figure, so it never repeats a waste line. The capped scenario
  now lists both away entries instead of "Nothing is going to waste".
- 2026-11-26: the remedies never start a hunt on their own (the operator:
  "I think it's the manager agent job to set up the workspace properly with
  triggers for issue hunting campaigns"). `backlog.hunt` reads "Keep the
  fleet busy by asking the manager to set up issue hunting" and, like the
  away-hours remedy, is `runs_inline`: accepting it opens a Manager
  conversation and goes to `/c/<id>`
  ([Backlog-Remedies.md → Hunt](Backlog-Remedies.md#6-hunt)). The fixtures
  carry the new line. The `fleet.backlog_low` alert that prompts the same
  conversation is not shown in the summary.
- 2026-11-26: G10 reads the proxy's existing families,
  `ah_llm_proxy_usage_tokens_total` and
  `ah_llm_proxy_usage_list_price_cost_usd_total`
  ([Remote-LLM-Proxy-Usage-Metrics.md](../Remote-LLM-Proxy-Usage-Metrics.md)),
  instead of the duplicates proposed here (`ah_llm_tokens_total`,
  `ah_llm_api_equivalent_usd_total`); `billing` comes from the account's
  credential (subscription or API key), and how that join is exported is
  the one open reconciliation point. G10's payload is unchanged; G11 to G13
  stay proposed.
- 2026-11-26: the tray's capacity row link takes the tree's path form,
  `agent-harbor://fleet/capacity/factor:<factor>` (it read
  `agent-harbor://fleet/<factor>`, which disagreed with "The tree stays in the
  app" in § Tray presentation and with the WebUI's `parseFleetPath`), found
  while building STL-M12.
- 2026-11-26: the tray's saving line names G10's window (its `from` and
  `to`): "this week" for the 7 days G10 serves, else the dialog's words for
  the span ("over the last 24 h", "over the last 30 days"). The section gave
  only the week's wording; found while fixing STL-M12's verification.
- 2026-11-26: size changes animate, with one edge fixed. The operator
  (verbatim): "can we animate a bit the resizing of the fleet metrics popup
  when the sections inside it are expanded and collapsed. Right now, there
  is a bit of discontinuity when you click them. I've actually imagined how
  it would work for the tray icon where it will always expand in a single
  direction (one edge docked to the tray, the other expanding and
  collapsing)." The WebUI dialog keeps its top edge where it opened and
  animates its height as nodes open and close
  ([§ The tree of details](#the-tree-of-details), Size changes); the tray
  popup keeps the edge docked to the tray and moves the other
  ([Fleet-Popup.md → Window](Fleet-Popup.md#window)). Both run the base
  duration at the ease-out curve and follow `ui.motion` and
  `ui.motionSpeed`.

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

**What it serves** (_amended 2026-11-25_,
[Fleet-Balance.md → Objective and the end state](Fleet-Balance.md#objective-and-the-end-state)):
the objective is to develop the operator's projects as fast as possible,
and decisions are the ultimate bottleneck. So the summary's job is to show
how far the fleet is from its end state, where the operator binds and the
reasonable remedies are exhausted, and the next step towards it: growing
what can be bought or built (inference, compute, ready work) while one of
them binds, then needing less steering while the operator binds, and
saying so when nothing reasonable is left. Its verdict is one of three:
something other than the operator limits the fleet (grow it), the operator
limits it and remedies remain (need less of them), or the fleet is near
the practical limit (reassure).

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
   ([Balance-Model.md → Perishable surplus](Balance-Model.md#perishable-surplus));
   and the machine capacity and inference quota left unused while the
   operator is away, when that raised the away-hours remedy
   ([Away-Hours.md → Going to waste](Away-Hours.md#going-to-waste),
   _amended 2026-11-26_).
5. **What should I do about it?** The one or two remedies that act on the
   limit, ready to run ([Remedies.md](Remedies.md); FBAL-AREQ3 to AREQ5,
   AREQ13). Ranked towards the end state
   ([Remedies.md → Ranking principles](Remedies.md#ranking-principles));
   when none is left and the operator binds, the answer is that nothing
   needs doing (_amended 2026-11-25_).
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
- **Honest about what is missing.** Until the server serves G1 to G9, most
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
3. **Losses are the balance's slack, measured.** "Lost to full machines"
   and "machines idle for want of accounts" are the same quantity seen from
   two sides: the sessions the other resources could have run while one
   resource bound. They are defined once ([§ Losses](#losses)) and drawn for
   every factor.
4. **No invented numbers.** Every number and series maps to a named source
   ([§ Data sources and gaps](#data-sources-and-gaps)). A presentation that
   lacks a source shows the designed unavailable state naming what is
   missing, never an estimate or a zero.
5. **Never colour alone, never API prices as spend.** State is carried by
   words and glyphs as well as colour; money is subscription-equivalent, and
   an API-rate figure is labelled as an equivalent
   ([WUI-AREQ1](../WebUI-PRD.md#wui-areq1)); offer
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

| Grade                     | Word                       | Glyph | WebUI tone (status-tone.ts)                |
| ------------------------- | -------------------------- | ----- | ------------------------------------------ |
| `idleFresh`               | idle: no active sessions   | ○     | error                                      |
| `idleSettling`            | idle                       | ○     | warning                                    |
| `idleCalm`                | idle                       | ○     | neutral                                    |
| `stalled`                 | stalled: active, no tokens | !     | error                                      |
| `low`, `belowTarget`      | below target: _p_ % of _t_ | ▼     | warning (never the waiting amber, round 1) |
| `nearTarget` (target set) | on target: _p_ % of _t_    | ●     | success                                    |
| `nearTarget` (no target)  | no target set              | none  | success                                    |
| `aboveTarget`             | above target: _p_ % of _t_ | ▲     | active                                     |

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
**thin light lines** (1 px, the brand colour at 55 %), the lowest dashed so
the two thin lines tell apart; the ideal
(`fleet.pulse.cpu-target`, 75 %) is the thin solid reference line at two
thirds of the height, and the scale's top is 1.5 ideals (112.5 %), higher
loads capped there. Every line is drawn in the brand colour below the ideal
and, above it, in a vertical gradient from the warning colour at the ideal
to the error colour at the top, so an overloaded machine shows as the
highest line turning red, the whole fleet overloaded as the average doing
so. That is the strip's tile; in the dialog (_round 2_) each line keeps
its own colour and dash above the ideal too, matching the legend, the
status is in the value text, and the scale's top grows to the window's
highest load, rounded up to 25 % (`CpuLoadChart`'s `statusColours` and
`top`).

**Lines rather than a band.** Both were drawn at the strip's 10 px in every
CPU scenario (a temporary comparison story, deleted once the operator
accepted the tile on 2026-11-25). Three lines are what the operator described and keep the strip's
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
the same threshold as the pressure rule of the host-room `full` verdict
([Fleet-Capacity.md → Signal 1](../Fleet-Capacity.md#signal-1-host-room)). The
verdict applies it only while the cores are busy too (proposed 2026-12-27;
approval: pending), so a host with work pinned to a few cores can show as
overloaded here and still take more work. Without PSI it is the 1-minute **load above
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

- **The bottleneck sentence** (_settled 2026-11-25_, replacing the headline
  "Limited by backlog: 6 of 14 sessions"): "The current bottleneck is ready
  work: 6 sessions can run; 14 could without it." Two at once: "…is
  accounts and machines: …"; balanced: "There is no bottleneck: the four
  capacities are balanced at 9 sessions."; nothing can run: "The current
  bottleneck is ready work: nothing can run."; unknown: "The current
  bottleneck is not known: operator not measured." The capacities are named
  in the operator's words: your answers (operator), inference (inference;
  _since 2026-11-25_, the operator: "I think accounts is a bit unclear.
  Inference capacity or just inference (or something similarly
  unambiguous) would be better"), machines (compute), ready work (backlog).
  Two capacities at once are "them": "…; 29 could without them." `bottleneckSentence` in
  `webui/shared/src/lib/fleet-summary/model.ts` renders it. _Amended
  2026-11-25_ ([FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):
  while the snapshot's `inference.acquisition` is `capped` (with its
  `reason`: `policy`, `authority`, `supply` or `rule`), the sentence says
  so after the numbers (the operator, 2026-11-25), "The current bottleneck
  is inference: 18 sessions can run; 30 could without it. Inference is at
  the workspace's limit.", and only its free remedies are offered
  ([Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped)).
- **The state** (_amended 2026-11-25_): the snapshot's `operator.near_limit`
  is `normal`, `remedies-left` or `near-practical-limit`
  ([Remedies.md → Near the practical limit](Remedies.md#near-the-practical-limit));
  until a server sends it, `practicalLimit` in
  `webui/shared/src/lib/fleet-summary/operator-numbers.ts` computes it from
  G7, G8 and the offered remedies. It decides how the bottleneck and the
  remedies read ([§ The tree of details](#the-tree-of-details), the root).
- **The capacities** as rows on one scale with the throughput rule
  ([§ The dialog](#the-dialog), Capacity now). _Superseded 2026-11-25:_ the
  balance square and its factor rows (2026-11-24), which had replaced the
  three bars (2026-11-18).
- **Other pools** in deficit, worst first, up to two.
- **Perishable surplus**: every qualifying entry in the dialog, the first one
  in the tray (quota resetting within 24 h, rented compute idle over an
  hour), in the waiting colour with a ⚠ glyph.

#### The balance square

_Superseded 2026-11-25 and removed from the code:_ the operator chose a
dialog whose capacities are rows on one scale ([§ The dialog](#the-dialog)).
The square drew the four capacities from one centre with the throughput as a
dashed square (proposed 2026-11-24 for
[FBAL-AREQ12](Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity),
whose question, "The 4 capacities can be drawn as a diagram that ideally
looks like a square, but a deficit in one area or excess in another make the
square uneven (does this make sense?)", the rows now answer: equal bars on
the rule are an even fleet, a short one is the bottleneck, the length past
the rule is slack). Neither the WebUI nor the tray draws it.

### Fleet rows

_Since 2026-11-25 not a section of the dialog:_ machines are in the Fleet
CPU indicator's executor status, accounts in the Inference capacity row and
the inference drill-down, work in the Sessions indicator and the Ready work
row. The table defines those numbers.

| Row          | Content                                                                              | Source (today → when served)                                                                            |
| ------------ | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------- |
| **Machines** | Executors by host-room verdict, offline ones hollow; names when six or fewer         | activity frame `executors[].online` (online/offline) → snapshot `fleet.machines` (verdicts, gap **G2**) |
| **Accounts** | Usable now, at a limit (with the soonest time one is back), needing sign-in, unknown | `GET /api/v1/account-limits` `accounts[].availability` → snapshot `fleet.accounts`                      |
| **Work**     | Running, ready, waiting on you                                                       | `activeAgents` and the inbox → snapshot `fleet.work` (ready: gap **G2**)                                |

Today's Inference row reads the account limits store directly:
`availability.state = now` is usable, `at` is at a limit until
`available_at_ms`, `unknown` with reason `signed_out` or `invalid` needs a
sign-in, and any other `unknown` is unknown. "In rotation" (the selection
policy's view) replaces "usable" once the snapshot is served.

### Remedies

The highest-ranked offered [remedies](Remedies.md#ranking), each one line with
one action: the tray popup shows two, the WebUI dialog three (the
`fleet.balance.remedies.offer-count` default). The line is the remedy's
**`summary`**, rendered by the server as an outcome first ("Keep the fleet
busy by reviewing the 2 plans waiting on you",
[Remedies.md → The summary line](Remedies.md#the-summary-line)), so every
presentation says the same words; the action is the remedy's **`href`**
(its page) unless `runs_inline` (no money, no decision) lets it run from the
summary. A remedy without a summary is not listed. With no offered remedy the
section says so (the popup omits it, per Fleet-Popup.md).

_Proposed 2026-11-25:_ **`operator.away_work`**
([Away-Hours.md → The remedy](Away-Hours.md#the-remedy-operatoraway_work))
is listed like the others, with its own outcome ("Use the hours you're away
by asking the manager to plan for them (about 60 session-hours a night)",
the figure in parentheses like the other remedies' "(about 6 more
sessions)", so the line fits one line at the dialog's default width; the
figure per night, capped by the fleet's observed peak, the
operator, 2026-11-25: "Cap + per night").
It is `runs_inline`: activating its line accepts it
(`POST /api/v1/fleet/remedies/{id}/accept`), which opens a Manager
conversation, and the presentation then goes to the `href` of the accepted
remedy, `/c/<conversation id>` (the tray opens the app there). It is offered
only on the away evidence, so a presentation never decides on its own
whether to show it.

_Settled 2026-11-25_ (the operator: "Own 'Going to waste' line"): a
**`release.*`** remedy (stop paying for idle capacity) does not raise
throughput, so it is never listed among the remedies or under "What's left
before the practical limit": it has its own line under a **Going to waste**
label below them, in every state, `near-practical-limit` included (under
"Nothing to do: this is a healthy load.").

### Drill-downs

Each factor opens a drill-down over a **time range**: 1 h, 24 h (the default)
or 7 d, chosen once above the plots it scopes. Every drill-down starts with
the factor's **supply and throughput** over the range, with the hours the
factor bound shaded; then the factor's loss ([§ Losses](#losses)); then the
factor's own measures.

#### Compute

| Plot                                      | What it shows                                                                                                                                                                                                                                                                                  | Source                                                         |
| ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| Machines: capacity and throughput         | `C` and `T` per sample; shaded where `state` includes compute                                                                                                                                                                                                                                  | balance history (gap **G3**)                                   |
| CPU per machine over time                 | Per executor, its load per sample (`busy_cores / cores + pressure`, the Fleet CPU table's figure; small multiples in the table's order, the most loaded first, on one shared scale that grows to the highest load), with the ideal's solid line (75 %); the latest value toned as in the table | balance history `?detail=executors` (gap **G4**)               |
| Unused while machines were the bottleneck | [Loss](#losses) of compute: sessions inference and ready work could have run while the machines had no room; total session-hours unused over the range                                                                                                                                         | balance history (gap **G3**)                                   |
| Sessions per machine                      | Working sessions per machine, last hour                                                                                                                                                                                                                                                        | activity frames `executors[]` (available, recorded while open) |

#### Inference

| Plot                                      | What it shows                                                                                                                                                                              | Source                                                      |
| ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------- |
| Inference: capacity and throughput        | `I` and `T` per sample; shaded where `state` includes inference                                                                                                                            | balance history (gap **G3**)                                |
| Unused while inference was the bottleneck | [Loss](#losses) of inference: sessions the machines had room for, with ready work, while no account could serve; total session-hours. Shaded: the spans with **no usable account** (below) | balance history (gap **G3**); the shading is available      |
| Account windows                           | Per account (up to 8, nearest their cap first), the account-wide limit window nearest its cap, in % used over the range, with the spans it was `limited`                                   | `GET /api/v1/account-limits/{id}/history` (available, AL18) |

**No usable account** spans are the intersection of every drawn account's
limited spans. A window is limited from a reading with `status = limited`
until the next reading that is not, or its `reset_at_ms`, whichever is first.
They are computed from the stored history and need no new source; their total
hours is the plot's headline figure.

#### Backlog

| Plot                                       | What it shows                                                                                                  | Source                                                                      |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| Ready work: capacity and throughput        | `B` and `T`; shaded where `state` includes backlog                                                             | balance history (gap **G3**)                                                |
| Ready and running work                     | `ready_work` and `running_work` per sample                                                                     | balance history samples `ready`, `running` (gap **G3**, fields added below) |
| Unused while ready work was the bottleneck | [Loss](#losses) of backlog: sessions quota and machines could have run with nothing ready; total session-hours | balance history (gap **G3**)                                                |
| Waiting on you                             | `waiting_on_operator` per sample; the inbox count now                                                          | balance history (gap **G3**); inbox (available)                             |

#### Operator

_Proposed 2026-11-24 ([Operator-Capacity.md](Operator-Capacity.md));
implemented in the WebUI dialog: the plots below in this order, each showing
its unavailable panel while its source is a gap (Attention always, until the
local daemon's attention store exists). "Waiting for input" draws the last
hour recorded while the page is open (A4) until the activity history (G1)
carries `waiting`._

| Plot                                          | What it shows                                                                                                                                                   | Source                                                |
| --------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------- |
| You: capacity and throughput                  | `O` and `T` per sample; shaded where `state` includes operator, the hours the operator was away hatched                                                         | balance history (gap **G3**, field `operator`)        |
| Your answer time                              | Median and 90th percentile of the [operator response latency](#operator-response-latency) per hour, present latency dashed, with the target as a reference line | G6 history (gap **G7**)                               |
| Waiting for input                             | Sessions waiting on the operator per sample, and the oldest wait                                                                                                | activity history `waiting` (G1); balance history (G3) |
| Unused while your answers were the bottleneck | [Loss](#losses) of the operator: sessions the other three could have run while the operator bound; total session-hours, present and away                        | balance history (gap **G3**)                          |
| Who answered                                  | Operator items answered by the operator, the manager and automatic answers, per day                                                                             | gap **G7**                                            |
| Attention                                     | Active minutes per hour by surface (small multiples), input volume, and the reading estimate with its method; shown only to the operator, from their own daemon | the local daemon's attention store (gap **G8**)       |

### Losses

For a factor `f` and each balance history sample where `state` names `f`
(alone or with another):

```text
loss_f = max(0, min(supply of the other factors) − supply_f)     [sessions]
```

and 0 in the other samples. Summed over samples times the sample step, it is
session-hours. This is the [deficit](Balance-Model.md#deficits) integrated
over time, so:

In the dialog every loss has one name, **unused** ("Unused while machines
were the bottleneck", "86 session-hours unused"; _round 2_); the names
below are the losses' own:

- **compute** — **lost to full machines** (the CPU-induced inference loss):
  quota and ready work that went unused because the machines had no room
  (Fleet-Economics.md's unmet demand of a compute-bound pool is the same
  number);
- **inference** — **machines idle for want of accounts**: room on the
  machines, with ready work, that no account could serve;
- **backlog** — **idle for want of ready work**: the `backlog_starved`
  waste of [Balance-Model.md → Balance history](Balance-Model.md#balance-history),
  in sessions instead of hours;
- **operator** (_amended 2026-11-24_) — **capacity waiting on you**: quota,
  machines and ready work that went unused because sessions waited on the
  operator; the `operator_bound` waste in sessions, split into present and
  away hours.

## Data sources and gaps

The summary's reads, all on the local daemon or the WebUI's server, with the
WebUI session cookie or the GUI token
([Fleet-Popup.md → Data feed](Fleet-Popup.md#data-feed)):

| #   | Read                                                                                                                  | Carries                                                                                                                                                                                                                                | Status                                                                                                                                                                                                                                                             |
| --- | --------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| A1  | `GET /api/v1/metrics/tokens?scope=fleet` (SSE, a frame every 2 s)                                                     | `activeAgents`, `tokensPerSec`, `targetTokensPerSec`, `idleSinceMs`, `scope`, `degraded`, `executors[]` (`deviceName`, `activeAgents`, `tokensPerSec`, `online`)                                                                       | **Available** (`crates/ah-rest-server/src/tray_metrics.rs`). `rateHistory` is on local frames only; a fleet frame has none. `501` without tray metrics.                                                                                                            |
| A2  | `GET /api/v1/account-limits`                                                                                          | Per account: `availability`, `windows[]` (`window_kind`, `used_percent`, `status`, `reset_at_ms`)                                                                                                                                      | **Available** (AL5)                                                                                                                                                                                                                                                |
| A3  | `GET /api/v1/account-limits/{account_id}/history?window_kind=&since_ms=&limit=`                                       | Readings of one window: `observed_at_ms`, `used_percent`, `status`, `reset_at_ms`; every reading 48 h, hourly to 30 d, daily to 180 d                                                                                                  | **Available** (AL18)                                                                                                                                                                                                                                               |
| A5  | `GET /api/v1/executors/summary`                                                                                       | `total`, `available`, `byOs`, `servers[]`                                                                                                                                                                                              | **Available.** One read shared with the navbar's "N/M executors" badge (`webui/app/src/services/executor-summary.ts`, 30 s)                                                                                                                                        |
| A4  | `GET /api/v1/inbox`                                                                                                   | Items waiting on the operator, each with `session.id`, `kind` and `enteredAt`                                                                                                                                                          | **Available** (the WebUI's InboxContext keeps it live)                                                                                                                                                                                                             |
| G1  | `GET /api/v1/metrics/tokens/history?from=&to=&step=&scope=`                                                           | `samples[]`: `at`, `activeAgents`, `tokensPerSec`, `targetTokensPerSec`                                                                                                                                                                | **Gap.** The feed keeps 30 s in memory and stores nothing.                                                                                                                                                                                                         |
| G2  | `GET /api/v1/fleet/balance` and the `balance` SSE event                                                               | The snapshot ([Balance-Model.md → Interfaces](Balance-Model.md#interfaces)), plus the factor verdicts the machines row reads                                                                                                           | **Gap** (FBAL-M1/M3). Needs the Fleet-Capacity signals, none of which is implemented.                                                                                                                                                                              |
| G3  | `GET /api/v1/fleet/balance/history?from=&to=&step=&pool=`                                                             | Samples and waste events; the sample fields this document adds below                                                                                                                                                                   | **Gap**                                                                                                                                                                                                                                                            |
| G4  | `GET /api/v1/fleet/executors/cpu` and `…/cpu/history`; history `GET /api/v1/fleet/balance/history?…&detail=executors` | Per executor: `cores`, `cpu_util`, `load1`, `psi_cpu_some`, `steal`, `online`; `…/cpu/history` the fleet's mean, min and max load per minute; the balance history adds `busy_cores`, `pressure` and `sessions` per sample              | **Gap.** The heartbeat carries `load` and `free_slots` only; the `ResourceUsage` CPU counters ([Executor-Enrollment.md §6.7](../Executor-Enrollment.md#67-scheduling-hook)) are specified and not sent. No CPU measure exists anywhere today.                      |
| G5  | `GET /api/v1/fleet/remedies?status=offered`                                                                           | Ranked offered remedies with `summary`, `runs_inline` and `href`                                                                                                                                                                       | **Gap** (Remedies.md). The three fields are added here.                                                                                                                                                                                                            |
| G6  | `GET /api/v1/inbox/response-times?window=24h`                                                                         | `window_seconds`, `count`, `median_seconds`, `p90_seconds` of answered requests                                                                                                                                                        | **Gap.** The inbox serves the items waiting now; nothing records when or why an item left.                                                                                                                                                                         |
| G7  | `GET /api/v1/inbox/response-times/history?from=&to=&step=`                                                            | Per step: `count`, `median_seconds`, `p90_seconds`, `present_median_seconds`, and `by_responder` (`operator`, `manager`, `auto_answer`)                                                                                                | **Gap** (proposed 2026-11-24, [Operator-Capacity.md](Operator-Capacity.md)). Needs G6's exit records and their responder.                                                                                                                                          |
| G8  | `GET /api/v1/operator/attention?from=&to=&step=` (local daemon only)                                                  | Per step and surface: `active_seconds`, `input_characters` by mode, `input_events` by action, `read_words_estimated` by method                                                                                                         | **Gap** (proposed 2026-11-24). The front-ends report nothing yet. Served to the operator's own GUI token or session only ([Operator-Capacity.md → Privacy](Operator-Capacity.md#privacy-and-consent)).                                                             |
| G9  | `GET /api/v1/operator/policies/codified?from=&to=`                                                                    | `count` and `by_destination` (`behavior_file`, `spec`, `knowledge_base`) of the policies codified from operator interviews                                                                                                             | **Gap** (proposed 2026-11-25). The interview and codification of [Operator-Remedies.md](Operator-Remedies.md) are not built.                                                                                                                                       |
| G10 | `GET /api/v1/metrics/tokens/by-model?from=&to=`                                                                       | Per model: `provider`, `billing` (`subscription`, `api`), `tokens_per_sec_now`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `api_rate_equivalent_usd`; for the window: `subscription_cost_usd` (Money) | **Gap** (proposed 2026-11-25). The tokens and list-price dollars are collected (`ah_llm_proxy_usage_tokens_total`, `ah_llm_proxy_usage_list_price_cost_usd_total`, _amended 2026-11-26_); the per-model read and the `billing` join from `account` are not served. |
| G11 | `GET /api/v1/sessions/breakdown?group_by=project,agent`                                                               | `groups[]`: `project`, `agent`, `working`, `waiting` now                                                                                                                                                                               | **Gap** (proposed 2026-11-25).                                                                                                                                                                                                                                     |
| G12 | `GET /api/v1/inbox/response-times/histogram?window=`                                                                  | `window_seconds`, `buckets[]`: `le` (s, `null` last), `count` (not cumulative)                                                                                                                                                         | **Gap** (proposed 2026-11-25). Needs G6's exit records.                                                                                                                                                                                                            |
| G13 | `GET /api/v1/operator/git-activity?from=&to=`                                                                         | `repositories[]`: `repository`, `commits`, `by_language[]`: `language`, `added`, `edited`, `removed`                                                                                                                                   | **Gap** (proposed 2026-11-25). Collected by the metrics session the operator named; names to reconcile.                                                                                                                                                            |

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
  2026-11-24_, also `operator` (the operator supply) and `operator_verdict`;
  _amended 2026-11-26_, also `spare_compute`, the sample's Σ `spare_sessions`
  from the executors' measured CPU and memory
  ([Balance-Model.md → Compute supply](Balance-Model.md#compute-supply-c)),
  which the away evidence counts as compute unused. Response:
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
cpu_util × cores`, `pressure` (the [CPU profile](#fleet-cpu-profile)'s,
  so `busy_cores / cores + pressure` is the machine's load) and `sessions`
  at the balance sample interval with the balance history's retention and
  serves them under `detail=executors` as `"executors": [{"executor",
"ownership", "cores", "samples": [{"at", "busy_cores" | null, "pressure" |
null, "sessions"}]}]` (`null` while offline). Visibility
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
- **G9 — policies codified** (proposed 2026-11-25). The count of policies
  codified from operator interviews over a window, by destination, the
  `ah_operator_policies_codified_total` counter's increase: `{"from", "to",
"count", "by_destination": {"behavior_file", "spec", "knowledge_base"}}`.
  The operator's numbers show it (Policies codified).
- **G10 to G13 — the tree's detail reads** (proposed 2026-11-25), each
  the sum or the latest value of a metric of
  [Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics),
  so the dialog and a dashboard agree; the shapes are the
  [fixtures'](fixtures/README.md). G10 reads the proxy's existing
  families (_amended 2026-11-26_, they replace the `ah_llm_tokens_total`
  and `ah_llm_api_equivalent_usd_total` proposed here;
  [Remote-LLM-Proxy-Usage-Metrics.md](../Remote-LLM-Proxy-Usage-Metrics.md)):
  `ah_llm_proxy_usage_tokens_total{agent,provider,account,model,type}` over
  the window, summed by `model` (`input_tokens` is `type="input"`,
  `cache_read_tokens` `cache_read`, `cache_write_tokens` the three
  `cache_write*` types, `output_tokens` `output`), and
  `ah_llm_proxy_usage_list_price_cost_usd_total` likewise for
  `api_rate_equivalent_usd`; the rate now from the activity feed per model.
  A model's `billing` comes from its `account`: an account whose stored
  credential is a subscription (OAuth or session) is `subscription`, an
  API-key account is `api`, and a model served by both is split by
  account. How the hub exports that join for dashboards is the one open
  reconciliation point. G11 is `ah_sessions{project, agent, state}`; G12 is
  `ah_operator_response_seconds`' buckets over the window; G13 is
  `ah_git_commits_total{repository}` and `ah_git_lines_changed_total{repository,
language, change}` (`added`, `edited`, `removed`). The operator has another
  session implementing the collection of such metrics; the names here are
  proposals to reconcile with it.
- **G5 — remedy lines.** The remedy record gains `summary` (one line in the
  operator's words, no price), `runs_inline` (the action needs no money and
  no decision, [Fleet-Popup.md → Remedies](Fleet-Popup.md#remedies)) and
  `href` (the WebUI path of the remedy's page). The WebUI remedy page itself
  is not specified yet; until it is, `href` points at the page that owns the
  action (the account limits page, the inbox item), and is `null` when no such
  page exists yet. A reader renders a remedy whose `href` is `null` without a
  link (FBAL-M4, 2026-12-10).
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

_Settled 2026-11-25_ (the dialog's layout, [§ The dialog](#the-dialog), at
the tray's size). The tray popup ([Fleet-Popup.md](Fleet-Popup.md)) presents
this content in a 360 px window, top to bottom:

- **Header**: the vital signs in words, as the tooltip gives them with its
  `degraded` suffix ("12 active · 3 waiting · answer 4m", then "3.4k tok/s ·
  88% on 5 machines").
- **Saving** (the operator, 2026-11-25): one line under the header,
  "Subscriptions saved $15.7k this week" ([§ The tree of details → Money](#the-tree-of-details)),
  when G10 and a recorded price are served; otherwise nothing. The period is
  G10's window (_amended 2026-11-26_): "this week" for 7 days, else the
  dialog's words for the span ("over the last 24 h").
- **Indicators**: the three, each a 24 px plot of the last hour (no window
  switch, no axes: the numbers are printed above each plot), the sessions'
  two lines, the burn against its target line, the CPU's three loads against
  the ideal with the executors' status ("6" in green, "◌1" in red); from the
  frames and reads the Background Process receives while the popup is open
  (G1 and G4's history extend them to the hour before). A click on one opens
  the app's dialog with that indicator in focus
  (`agent-harbor://fleet?focus=<sessions|burn|cpu>`).
- **The bottleneck sentence** and **what would help**: two remedies, their
  summary lines, each a button, in the three states of
  [§ Balance](#balance) (_amended 2026-11-25_): at `normal`, the sentence
  and the first two remedies, the first highlighted; at `remedies-left`,
  the sentence, then "What's left before the practical limit" and the first
  two remedies but `backlog.unblock`, the away-hours remedy first and the
  first highlighted; at `near-practical-limit`
  ([Remedies.md](Remedies.md#near-the-practical-limit)), the reassuring
  sentence in its place and "Nothing to do: this is a healthy load." in the
  remedies' place. While acquisition is capped, the sentence ends
  "Inference is at the workspace's limit." A `release.*` remedy is not
  among the two: it has its own "Going to waste" line in every state.
- **Capacity now**: the four rows with their bars and the throughput rule,
  no trends; a row opens the app on its drill-down
  (`agent-harbor://fleet/capacity/factor:<factor>`, _amended 2026-11-26_:
  the tree's path below, the form the WebUI's `parseFleetPath` reads;
  `<factor>` is `operator`, `inference`, `compute` or `backlog`).
- **Going to waste**: the first line of the Going to waste list
  ([§ The dialog](#the-dialog)): the first perishable entry, else the
  first away-hours entry (_amended 2026-11-26_).
- The footer. **What changed** stays in the app (the window has no room for
  history beyond the indicators' hour).
- **The tree stays in the app**: the popup shows the root only, and every
  row that is a node in the dialog opens the app's dialog at that node,
  `agent-harbor://fleet/<path>` (an indicator: `sessions`, `burn`, `cpu`; a
  capacity: `capacity/factor:<factor>`), because the areas need the
  dialog's width.

☐ The app does not yet handle `agent-harbor://fleet?focus=…` or
`agent-harbor://fleet/capacity/factor:<factor>`; they are built with the tray
popup.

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
  spaced. A tile opens the fleet dialog with **its own indicator in focus**
  at the top, larger and with axes (_since 2026-11-25_, the operator: "there
  is natural expectation that clicking on the indicators will reveal
  more"; [§ The dialog](#the-dialog)); a click in a gap between the tiles
  opens the dialog with none in focus (a pointer convenience: the tiles are
  the keyboard's way in). The tiles, left to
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
- **Motion.** Nothing in the strip or the dialog animates for its own sake.
  The one movement, the dialog scrolling its focused indicator into view,
  and the loading skeletons' pulse follow `ui.motion` (System, On, Off) and
  `ui.motionSpeed`, the OS's reduce-motion setting where `ui.motion` is
  System ([Design-System.md → Motion](../Design-System/Design-System.md)).
  The operator, 2026-11-25: motion settings apply to every surface,
  including the tray.
- **The dialog.** Its indicators are the strip's series, so they update with
  every frame and CPU read while the dialog is open; the 24 h window reads
  the day once when chosen and appends the live samples after it.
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

_Settled 2026-11-25._ The operator chose among the three concepts of the
redesign (2026-11-25, verbatim):

<!-- cspell:disable -->

> Verdict sentence near the top, but the claim should be "the current
> bottleneck is ...". I think the top of the popup should still show a more
> detailed version of the indicators as there is natural expectation that
> clicking on the indicators will reveal more. The remedies should also be
> described in a different language such as "Make agent harbor more autonous
> by ..."

<!-- cspell:enable -->

The shared `Modal` frame (POP-19 to POP-24), `md` (672 px), titled **Fleet**,
its subtitle the tray header line ("12 working on 5 machines · 3.4k tok/s · 88%
of target", with the `degraded` suffix when the feed fell back). Escape, the
backdrop and × close it; focus returns to the strip.

The operator then added the operator's own numbers and asked for a light
first screen (2026-11-25, verbatim):

<!-- cspell:disable -->

> I think the CPU indicator in the detailed view may have a way to switch
> between the time-series information and one of the present moment views we
> were considering earlier (could be simple dot-like pickers between the
> indicator) - It could be the sorted bars which on mouse over show the
> executor hostname. I also appreaciate the operator's metrics we were
> discussing earlier. We can potentially show the operator activity timeline
> below the 3 indicators taking the full width of the screen potentially (But
> I don't insist on any specific design). We can also show some vanity
> metrics such as how much input the operator provider or how much words
> we've estimated to have been read (you can salvage some of our previous
> ideas here potentially as well)
>
> I think the span for operator activity should cover the last week by
> default. I don't see how a metric like "autonomy gained" can work. I guess
> one metric to track is how many times the manager was able to resolve a
> blocked session without user input. We don't want to cram the first
> screen with too much data, but the design should allow the user to explore
> such interesting metrics.
>
> I guess the autonomy metric ("resolved without you") can also inform how
> we frame the remedies that we suggest. If this metric is already very
> high, and the operator attention seem to be the limiting factor and the
> operator is already putting in a lot of hours, etc, we can say something
> reassuring that the fleet is already operating near what's practically
> possible

<!-- cspell:enable -->

The operator then proposed the dialog's information architecture
(2026-11-25, verbatim):

<!-- cspell:disable -->

> I guess we can also have a design where clicking the detailed indicators
> brings more informatio of the given kind in the place where the vanity
> metrics are being shown by default. For example, the token per second kind
> can show breakdowns per model. It can show API rate equivalent money spent
> when the user is using subscriptions, etc. In the vanity section we can
> also track git commits and lines added/edited/removed. Perhaps the whole UI
> can be considered like a tree of expanding details where each opened node
> creates a vertical area below for the expanded content. Does it make sense?
> Then commits can be broken down per respository and the lines can be broken
> down per language. I have another session where the colleciton of such
> metrics is currently being implemened.

<!-- cspell:enable -->

#### The tree of details

The dialog is **a tree of expanding details**. The first screen is the root;
every row that can say more is a **node**: selecting it opens its **area**
directly below the row, the full width of the dialog, pushing what follows
down (not a modal, not a page); nodes inside an area open further levels
below themselves.

- **One open node per level**: opening a sibling closes the other, so the
  dialog never grows into a wall of open areas. The open nodes form one
  **path** (`burn`, `commits/repo:agent-harbor`, `capacity/factor:compute`).
- **Trail**: while any node is open, a sticky line at the top of the dialog
  shows the path as breadcrumbs ("Fleet › Commits › agent-harbor"); a crumb
  closes what is open below it, and **Collapse all** closes everything.
- **Affordance and open state**: every node shows a disclosure chevron
  (the tiles' "Details ›", a chevron at the right of each "You" number,
  capacity, machine, repository and root row); it
  points right while closed and turns down while open, and an open row
  takes the selected fill (`bg-surface-hover`) with heading text (an open
  tile or number: the brand outline). A remedy, which goes to a page,
  ends in an arrow instead, so a click's result is predictable.
- **Framing**: an opened root row (Capacity and waste, What changed) and its
  area are one surface: the row is the area's header, on one fill (no
  hairline: one boundary), with no second title and no ×; the row's
  chevron closes it. Other
  level-0 areas are one hairline frame with their heading and ×. A nested
  area (level 1) has no frame of its own: it is a fill step
  (`bg-surface-inset`) at the parent rows' inset, and the rows inside the
  commits area (repositories, and languages at every depth) share one
  column grid and one bar scale (the busiest language over every
  repository), so names, bars and values start at the same x and a bar's
  length means the same at every depth. The sticky trail has no rule; its
  fill separates it, and it is pinned flush to the body's scroll edge (its
  sticky offset is minus the body's top padding), so nothing scrolls
  visibly above it.
- **Keyboard**: a node is a button (`aria-expanded`); Enter or Space opens
  or closes it, and the opened area's heading takes the focus. **Escape**
  is handled at the dialog's level, wherever the focus is (inside an
  area, on the panel after a deep link, on the page after an area closed)
  while the dialog is the top-most modal (_round 3_: the shared Modal's
  stack, `isTopModal`); a modal opened on top of it owns its own Escape,
  the focus on the page included:
  it closes the deepest open node and returns the focus to its button;
  with nothing open, Escape closes the dialog. Each area but a root row's
  has a × that closes it; the ×, a crumb and Collapse all also return the
  focus to the closed node's button.
- **Scrolling and motion**: an opened area, whether the user or a deep
  link opened it, scrolls into view below the sticky trail with the row
  that opened it: not at all when the row and the area already show;
  else until the **opener row** (a tile, a "You" number, a capacity,
  machine or repository row, a root row) meets the trail's bottom, so the
  row keeps its open fill in view, the area hangs from it and the scroll
  edge is a row's boundary, never a line cut in half (_round 3_: also when
  the row and the area would fit lower down). The trail's height is
  measured, not assumed (the row's `scroll-margin-top`), after layout,
  whatever holds the focus and in every browser, and the scroll goes
  through the motion helper (`ui.motion`, `ui.motionSpeed`); nothing else
  moves.
- **Size changes** (the operator, 2026-11-26: "can we animate a bit the
  resizing of the fleet metrics popup when the sections inside it are
  expanded and collapsed"): when a node opens or closes, the dialog's height
  animates from the height on screen to the new one instead of jumping, over
  the base duration (`--motion-duration-base`, 200 ms × `ui.motionSpeed`) at
  the ease-out curve. The dialog is a centred modal, so it has no anchor to
  dock to: its **top edge stays where it opened** and it grows and shrinks
  downward, so the row that was clicked does not move; when growing would
  pass the viewport's bottom margin, the top moves up just enough (the
  dialog stops at 85 % of the viewport and the body scrolls), and the top
  stays at its new place when the dialog shrinks again. The content is laid
  out at its final size from the first frame and only the dialog's bottom
  edge moves (no reflow, no scrollbar coming and going mid-way). A click
  mid-way reverses from the height on screen without a jump. With motion off
  (`ui.motion` Off, or System and the OS's reduced motion) the change is
  instant. The scroll that brings an opened area below the trail runs once
  the size has settled, against the final geometry, and the opened area's
  heading takes the focus at once. Built on the shared `Modal`'s
  `animateSize` and `lib/motion.ts`'s `animateHeightChanges`
  ([Design-System.md → Motion](../Design-System/Design-System.md#motion));
  the tray popup does the same with its docked edge
  ([Fleet-Popup.md → Window](Fleet-Popup.md#window)).
- **Memory and deep links**: the path lasts while the dialog is open (a
  re-render keeps it; closing the dialog forgets it), and it is the deep
  link's: `agent-harbor://fleet/<path>`, each segment URL-encoded
  (`parseFleetPath`). Clicking a strip tile opens the dialog on the root
  with that tile highlighted and its Details focused (see the fold, below);
  ☐ the app's handling of the link from the tray is built with the tray.
- **Depth**: three levels at most (root, a node, a node within it). A
  fourth would scroll its row out of sight; what is deeper belongs on its
  own page, linked from the area.

**The root** (the first screen). The operator, 2026-11-25 (verbatim):

<!-- cspell:disable -->

> The current detailed indicators are way too large. I was imaging the 3 of
> them sitting side by side. We really need to make sure that the verdict is
> above the fold. I think the compact You section should be above the
> verdict.

<!-- cspell:enable -->

Top to bottom:

1. **The indicators, side by side**: three tiles in one row, each a third
   of the dialog: the indicator's name and **Details ›** (its node), its
   number in large type ("14 working", "3.3k tok/s", "62% average"; the
   CPU's average in the warning colour above the ideal and the error colour
   above 100 %), one line of words ("3 waiting · answer 4m", "▼ 86% of
   target" with the ▼ in the warning colour, never the waiting amber;
   the machines in **one rule** (_round 2_): "6 machines online" in the
   secondary text colour while every machine is online, "1 of 6 machines
   offline" in the error colour while any is offline; the CPU's state is in
   its average's tone, and the strip keeps its accepted green count), and a
   **32 px chart of the last hour** (about three times the strip tile's)
   with "−1h" and "now" as its axis labels. Under the axis row every tile
   has **one legend row**, a swatch and a short name for each line and
   rule the chart draws, so the three tiles keep one height: the sessions'
   "— working ┄ waiting", the burn's "— tok/s ┄ target", the CPU's
   "— avg — high ┄ low — ideal 75%" (the full names on hover), or
   "▮ machines — ideal 75%" in its machines view. The charts: the
   sessions' two step lines (working as a step line over a faint fill,
   waiting dashed in the waiting colour, each **a 5-minute mean** rounded
   to a whole count, on a scale from 0: twelve steps over the hour, as a
   minute was 3 px at the tile's width and the lines crossed at every
   flicker; the last step holds to the latest sample), the burn against its
   **target** (a dashed rule), the CPU's three loads against the **ideal**
   (a solid rule). In the dialog the CPU's lines **keep their own colour
   and dash** (the average the brand colour, 1.5 px; the highest the brand
   colour at 55 %, 1 px; the lowest the same, dashed), the ones the legend
   shows: line colours are not status colours, so an overloaded highest
   stays its line's colour and the status is in the value text (the
   strip's tile keeps its accepted warning-to-error gradient). The CPU
   tile's scale keeps the average and the ideal readable (_round 3_): the
   hour's highest average, or the ideal when higher, with a quarter's
   headroom, rounded up to 25 %, never below 1.5 ideals; a highest load
   above that top leaves the plot (never riding its edge), marked where it
   does by a row of short upright ticks along the top edge (3 px tall, 1 px
   wide, every 3 px) in the highest line's colour, never the lowest line's
   flat dashes; the highest's legend entry says so in its tooltip
   ("…; upright ticks along the top where it is above this scale"). The
   area's plot keeps the full scale (the window's highest load, rounded
   up). A chart with no line yet (its samples cover under two minutes)
   says why at its foot, clear of its rule: "collecting since this page
   opened", or "not reported" while the feed is a gap, and its legend row
   stays empty (no lines to name; the row keeps the tiles' one height).
   With no CPU sample at all the CPU plot draws no ideal rule either: an
   unlabelled rule with nothing to read against it says nothing. With no burn read the burn's line
   says "rate and target not reported", never a bare dash. The CPU tile keeps
   its **dot pager** (two 8 px dots, "Over time" and "Each machine now" in
   their tooltips, each a 24 px target, `ui.fleet.cpuView`), centred in its
   axis row between "−1h" and "now", so it adds no height; its machines
   view is the bars at 32 px with the same hover and keyboard readout.
   Below a dialog width of 380 px the tiles stack, each a row with its
   numbers at the left and its chart at the right, without the time labels
   and the legend row (the pager stays); the "You" numbers take two
   columns below 420 px.
2. **You**: four numbers over the activity span (7 days by default):
   **Resolved without you** (its share under it, "42% of answers"), **Your
   answers** (the median answer of 24 h under it, or "no answers in the
   last 24h" while that window holds none), **Active time** and
   **Commits** (lines added and removed under it). Each is a node, with the
   disclosure chevron at its top right. Counts of 1,000 and more are
   compact ("1.2k"); every duration in the dialog has one format, the
   app's compact one ("45s", "4m", "1h58m", "55h35m"; hours are not folded
   into days), and every clock time one, the 24-hour clock ("13:40").
   While none of the four is reported (a server of today), one line takes
   their place and says what they need, each need in one form, the reader
   and what it records (_round 3_: "Your numbers aren't reported: they
   need the server to record your answers, your own daemon to record your
   active time and the git activity collector to record your commits.").
   One screen says "yet" once: the not-measured verdict keeps it ("…does
   not measure the four capacities yet."); the You line, an unavailable
   block's title ("Remedies: not reported"), the remedies' gap line ("The
   server does not suggest remedies.") and the rows' summaries do not.
3. **The bottleneck** (question 3): one sentence,
   [the bottleneck sentence](#balance) ("The current bottleneck is your
   answers: 9 sessions can run; 14 could without it."; two at once, "…
   could without them."; while the workspace's policy caps acquisition, it
   ends "Inference is at the workspace's limit.",
   [Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped)),
   wrapped with `text-wrap: pretty` so no word is left alone on its last
   line; then **what would help** (question 5): up to three remedies, each
   its [summary line](Remedies.md#the-summary-line), an outcome first, the
   first highlighted, each a button to its `href`, its line wrapped with
   `text-wrap: pretty` too. Without the balance: "The current bottleneck
   is not measured:" and the gap's need in words ("… the server does not
   measure the four capacities yet."); without remedies, their unavailable
   panel. The section follows
   the state of [Remedies.md → Near the practical limit](Remedies.md#near-the-practical-limit)
   (_amended 2026-11-25_,
   [FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):
   - `normal`: as above.
   - `remedies-left`: the bottleneck sentence stands, `backlog.unblock`
     ("Get 13 sessions moving again by answering them") is not listed, and
     the remaining remedies follow "What's left before the practical
     limit", the first highlighted. The away-hours remedy
     ([Away-Hours.md](Away-Hours.md)) is first among them, because it asks
     for no more of the operator than the conversation.
   - `near-practical-limit`: the sentence reassures ("The fleet is running
     close to what's practically possible: the manager already resolves 86%
     of blocked sessions on its own, and you've been active 41 h over the
     last 7 days."), the bottleneck sentence follows in the secondary text
     colour with "That is expected at this level of autonomy.", and
     "Nothing to do: this is a healthy load." takes the remedies' place, in
     the success colour after a check mark (a quiet positive cue; the words
     say it, never the colour alone).

   In every state a `release.*` remedy ("Stop paying for idle capacity by
   stopping rent-01, idle 1h24m") is never among those remedies: it has its
   own line under a **Going to waste** label below them (the operator,
   2026-11-25: "Own 'Going to waste' line"), a section's gap below the
   remedies or "Nothing to do", so the two read as separate blocks.
   A remedy row ends in an arrow (→): it goes somewhere. "What's left
   before the practical limit" and "Going to waste" are section labels in
   the "You" label's style. Lone numbers (the "You" values, "answer 11m",
   "median 11m", the tiles' numbers, figures) use proportional figures, so
   "111" does not read "1 1 1"; tabular figures stay where a column aligns
   (tables, the capacity values, the axes).

4. Two root nodes as rows: **Capacity and waste** and **What changed**,
   each with a **live one-line summary** at its right, in the row's own
   height, never repeating the verdict above them (_round 2_), wrapped
   with `text-wrap: pretty` when it needs a second line. Capacity and
   waste names **what is going to waste**, from the same list as its
   Going to waste section (_round 3_), so the two never disagree: a rented
   machine idling and quota that resets unused, the account named ("rent-01
   (rented) idle 1h24m · team-pool-b's quota resets in 20h, 60
   session-hours unused", "Nothing is going to waste", the section's own
   words). A rented machine
   whose release remedy the root already shows on its Going to waste line,
   directly above the row, is not said again: the row leads with the rest
   ("team-pool-b's quota resets in 20h, 60 session-hours unused"), or says
   "Nothing else is going to waste". Machines below the ideal load are spare
   room the capacity bars show, not waste, except the away hours' unused
   capacity while it raises the away-hours remedy, which the list names
   after the perishable entries ("… · Machine capacity unused while you're
   away, about 45 session-hours a night", _amended 2026-11-26_). What changed names the current
   bottleneck, in the verdict's words and from the same snapshot, since
   when it has held and what it was before, in one time form, the 24-hour
   clock with how long ago (_round 3_: "Bottleneck: inference since 09:00
   (2h ago), was your answers", "Bottleneck: your answers throughout the
   last 24 h", "Bottleneck: machines since 13:40 (1m ago), was balanced");
   when a capacity joined the one that still binds, it says so rather than
   "was", which would read as if the first had stopped ("Bottleneck:
   inference since 09:12; your answers joined at 13:40 (2m ago)"); a run
   shorter than 15 minutes does not end a run. While the read is a gap the summary says what is missing in words
   ("Not measured: the server does not measure capacity", "Not
   recorded: the server keeps no capacity history"). A row is **one
   surface**: the tiles' fill (`bg-surface-inset` at 60 %), no hairline,
   the hover fill, its label at the shared inset (`inset-card`, the tiles'
   and the remedies' text edge) and its disclosure chevron at the right,
   after the summary, like every other node's.

**Words in the areas** (_round 2_). The sessions a capacity left unused
while it was the bottleneck have one name and one title pattern: "Unused
while machines were the bottleneck", "Sessions that could have run if
machines hadn't been the bottleneck.", "86 session-hours unused"; when
there are none, one line says so instead of a flat plot ("No sessions went
unused because of your answers over the last 24 h."). "Binds" is not a user
word: a capacity "is the bottleneck" ("Now 9 sessions: the bottleneck.").
Going to waste lists the perishable surplus, quota as
"team-pool-b's quota resets in 21h, 32 session-hours unused", then
(_amended 2026-11-26_) what the away hours left unused, per night, from the
snapshot's `away_waste`: "Machine capacity unused while you're away, about
45 session-hours a night", "Inference quota unused while you're away, about
15 session-hours a night"
([Away-Hours.md → Going to waste](Away-Hours.md#going-to-waste)); with
nothing in the list, "Nothing is going to waste." A pool of its own in deficit is a
bottleneck, not waste: its line, in the verdict's grammar ("Sessions that
need macOS: the bottleneck is machines; 2 can run, 5 could without it."),
follows the capacity rows (_round 3_). The capacities' key ("The rule is
what runs (6); a bar past it is spare.") sits under the Capacity now
header, directly above the bars, so an open drill-down never pushes it
away from them. No
route, endpoint or gap id is user text: each gap's need is a sentence ("The
server does not measure the four capacities yet.",
`GAP_NEEDS`), the read it stands for only in the tooltip (`GAP_SOURCE`).

**The fold.** The verdict is visible without scrolling, with nothing open,
at the dialog's default size and at the **minimum supported viewport of
600 px tall**, at widths down to 400 px.
`webui/app/scripts/check-fleet-dialog-fold.mjs` measures the verdict's
bottom edge against the bottom of the dialog's visible body in five
dialog states at 1280 × 600, 1280 × 800, 480 × 600 and 400 × 700 and fails
when it is below; the `components-fleetpulse--dialog-on-target` story's
play function makes the same check at the story's viewport. So that it
holds when the dialog opens from a strip tile, a tile click **highlights**
its indicator without opening its details, and its **Details ›** takes the
keyboard focus, so Enter opens them. The highlight means "came from here":
a fill one step stronger than the other tiles, distinct from an open
indicator (the brand outline), and it clears as soon as any node opens. An open node moves the verdict down by design: the user chose
to read further.

**An indicator's details open below the row of indicators** (above "You"
and the verdict, pushing them down): the indicator's large plot with axes
and its **1h / 24h** window switch, then its kind's detail below.

**Each node's area:**

| Node                                                        | Area                                                                                                                                                                                                                                                                                                                           | Further levels                                                                                                                                                                          | Reads         |
| ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------- |
| **Sessions** (indicator)                                    | Working and waiting sessions now per project and agent; how long your answers took over the span, as a histogram in the `ah_operator_response_seconds` buckets                                                                                                                                                                 | —                                                                                                                                                                                       | G11, G12      |
| **Token burn** (indicator)                                  | Per model: its share of the span's tokens (a bar), its rate now, its cache hits (cache reads over all input), how it is paid (subscription or API), and what its tokens would cost at the provider's API rates; above the table, the API-rate equivalent of what the subscriptions served ("an equivalent, not what you paid") | —                                                                                                                                                                                       | G10           |
| **Fleet CPU** (indicator)                                   | Every machine, the most loaded first, offline last: load, pressure, cores, sessions now                                                                                                                                                                                                                                        | A machine: its load (busy share plus pressure, the table's figure) over the Fleet CPU area's window, uncapped on the CPU scale rule, the busy share dashed beside it, against the ideal | G4, A1        |
| **Your answers**, **Resolved without you**, **Active time** | Your activity: the lanes over the span (24h / 7d / 30d) and every operator number, today and over the span ([below](#the-operators-numbers))                                                                                                                                                                                   | —                                                                                                                                                                                       | G1, G6–G9     |
| **Commits**                                                 | Commits per repository over the span, the busiest first                                                                                                                                                                                                                                                                        | A repository: its lines added, edited and removed per language                                                                                                                          | G13           |
| **Lines changed**                                           | Lines added, edited and removed per language over every repository                                                                                                                                                                                                                                                             | —                                                                                                                                                                                       | G13           |
| **Capacity and waste**                                      | The four capacities on one scale with the throughput rule and their trends; then what goes to waste                                                                                                                                                                                                                            | A capacity: its drill-down ([§ Drill-downs](#drill-downs)), with its range switch                                                                                                       | G2, G3, A2–A4 |
| **What changed**                                            | The bottleneck's last three changes over the range                                                                                                                                                                                                                                                                             | —                                                                                                                                                                                       | G3            |

Every area shows its read's unavailable state while the read is a gap;
today all of G10 to G13 are, so on a server of today the areas name what
each needs.

**Money: what the subscriptions saved.** The operator, 2026-11-25
(verbatim):

<!-- cspell:disable -->

> In the particular popup here, I think the user alreayd knows how much they
> are paying for subscriptions. We can show this if there is room (the user
> may actually not know it if they have set up agent harbor to acquire new
> subscriptions automatically), but many users do care just exactly how much
> their subscription is saving them.

<!-- cspell:enable -->

The Token burn area leads with **"Your subscriptions saved $X vs API rates
over the last 7 days."**: the API-rate equivalent of the tokens the
subscriptions served (the sum of `api_rate_equivalent_usd` over the models
billed `subscription`, cost lineage `apiEquivalentUsd`) less what the
subscriptions cost over the same days (G10's `subscription_cost_usd`, cost
lineage `realUsd`), never below zero. **Proration**: each subscription's
price per billing period, from the recorded cost inputs of
[Fleet-Economics.md](Fleet-Economics.md#cost-inputs), times the window's
days over the period's days (30.44 for a monthly plan), summed over the
subscriptions active in the window. Under it, one line gives both figures
("Their tokens were worth $15.9k at API rates; the subscriptions cost $184
over the same days"), because a user whose subscriptions Agent Harbor
acquires automatically may not know what they pay. Each model's row shows
its API-rate equivalent, labelled "At API rates". Without a recorded price
the area says the saving is unknown and shows the equivalent alone. Money in
the UI follows [WUI-AREQ1](../WebUI-PRD.md#wui-areq1)
as the operator revised it (2026-11-25: subscription-equivalent dollars,
API-rate equivalents in detail views, savings).

#### The operator's numbers

The same sums the operator-capacity metrics export
([Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics)),
so the dialog and a Grafana dashboard agree
(`webui/shared/src/lib/fleet-summary/operator-numbers.ts`):

| Number               | Definition over a window                                                                                  | Read | Metric                                                                                                             |
| -------------------- | --------------------------------------------------------------------------------------------------------- | ---- | ------------------------------------------------------------------------------------------------------------------ |
| Active time          | Seconds active in any surface                                                                             | G8   | `ah_operator_surface_active_seconds_total`                                                                         |
| Typed or dictated    | Characters entered by typing or dictation (pasting is not the operator's effort)                          | G8   | `ah_operator_input_characters_total{mode=~"typed\|dictated"}`                                                      |
| Words read           | Estimated words read, the viewport method plus the gaze method where enabled                              | G8   | `ah_operator_read_words_estimated_total`                                                                           |
| Your answers         | Blocked items answered by the operator                                                                    | G7   | `ah_operator_responses_total{exit="answered", responder="operator"}`                                               |
| Resolved without you | Blocked items answered by the fleet manager or an automatic answer, and their share of all answered items | G7   | `ah_operator_responses_total{exit="answered", responder=~"manager\|auto_answer"}` over the same with any responder |
| Median answer        | The median answer time of the last 24 h                                                                   | G6   | `ah_operator_response_seconds` (its median)                                                                        |
| Policies codified    | Policies codified from operator interviews                                                                | G9   | `ah_operator_policies_codified_total`                                                                              |

"Resolved without you" is the autonomy the operator can see: how often a
blocked session went on without them. An "autonomy gained" figure was
considered and dropped (the operator, 2026-11-25: "I don't see how a metric
like "autonomy gained" can work"): no measurement says how much of a
change in that share a codified policy caused. Policies codified stays a
plain count.

**Dropped, and why** (2026-11-25): the vital-sign tiles (the indicators
replace them, larger and with axes); the balance square and its factor rows
(superseded by the capacity rows: lengths on one scale with the throughput
rule answer "what limits it and how much slack" without a shape to learn);
the fleet rows (machines are in the CPU indicator's executor status and its
machines view, accounts in the Inference row and its drill-down,
work in the Sessions indicator and the Ready work row); the burn plot under
the tiles (the Token burn indicator is that plot); concept A's day lanes
(What changed, each row's trend and Your activity carry the day); concepts
B (the pipe) and C (the day); "autonomy gained" (above).

**A capacity's drill-down** opens below its row in Capacity and waste
(level 1 of the tree): one line on what the capacity measures with its
current supply, the **1h / 24h / 7d** range switch (the one segmented
control, `.segmented`, as a radio group) at the right, then the plots
([§ Drill-downs](#drill-downs)), each with a one-line blurb. Machines starts
with **CPU per machine now**, the profile 96 px tall beside the load axis
the Fleet CPU area uses (the scale's top, the ideal, 0 %), on that area's
scale (_round 3_: the highest machine's load rounded up, uncapped, so 111 %
and 172 % never draw alike), with a readout
per row on hover or the arrow keys (the machines it stands for, their CPU
and waiting shares, overloaded or not) and a hidden table of every
machine. Every list of machines in the areas (CPU per machine over time,
sessions per machine, the Fleet CPU table) is the CPU read's machines,
online and offline, so they agree with each other and with the tile, in
one order, the table's (the most loaded first, offline last); host names
are in the body face, their cores and "rented" muted. "CPU" is one
measure everywhere (_round 3_): **CPU per machine over time** plots each
machine's **load** (busy share plus pressure, the table's figure) on the
profile's scale, its latest value the table's, toned as there (above the
ideal the warning colour, an overloaded machine the error colour). A small
multiple whose history covers under a tenth of the range shows each row's
value only (no sparkline of a few ticks), still at the right edge, with
the line saying since when it is recorded.

**Charts in the areas.** Legends sit above their plots everywhere. A target
is a dashed rule (the burn's, your answer time's), an ideal a solid one
(the CPU's 75 %), each named in the legend; in your answer time the median
while present is the brand colour dashed, so it is not mistaken for the
grey target, and the axis steps evenly in durations (0, 30m, 1h, 1h30m…
or 0, 1h, 2h; _round 3_). A target or ideal rule is drawn over the lines,
so a line along the floor never hides it, and zero sits 3 px above the
baseline, a hairline at the plot's foot, so a series that stays at 0
("Ready") reads as a line resting on the floor, not as the floor. Every
plot's floor reads "0", whatever its unit (never "0s"), and every value
tick has its grid line, the baseline included, in the structural hairline
(`--border-default`), faint but visible in every theme. The Fleet CPU area's chart has a legend above it (Average,
Highest, Lowest and the ideal, each swatch the line's own weight, opacity
and dash), its lines keep those colours above the ideal too, and its scale
grows to the window's highest load; its machine table colours a **value**
by load (above the ideal the warning colour, an overloaded machine the
error colour), as do the latest values of CPU per machine over time, and
names Pressure (the demand the cores could not serve) in its tooltip and
footnote. A machine's own plot follows the Fleet CPU area's 1h / 24h
switch, and over a day its axis names the weekday. The sessions' step
lines bucket a minute over the hour, 5 minutes over the day. Bands that
mean a failure ("No usable account") take the error tint; the bottleneck's
bands the waiting tint. "Who answered" names its window ("over the last
24 h") and sums the same per-hour counts as the "You" numbers, so a day
never holds more than its week. A ready-work line that stays at zero says
so in its legend ("Ready: nothing over the range").

**Words.** The capacities are **You**, **Inference**, **Machines** and
**Ready work** everywhere in the dialog, titles and legends included
("Inference: capacity and throughput", "The bottleneck: inference"), and
"inference capacity" in a sentence that needs the noun (_settled
2026-11-25_, the operator: "I think accounts is a bit unclear. Inference
capacity or just inference (or something similarly unambiguous) would be
better"); accounts stay the accounts themselves (their windows, their
quota). "machines", never "executors", in user text. The dialog's subtitle
counts the machines from the same read as the CPU tile ("14 working on 6
machines", "on 5 of 6 machines" while some are offline). A plot whose read is a gap shows the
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
  (step line for counts), an optional faint area, a thin reference line (solid
  for an ideal; dashed for a target, as the dialog's burn tile draws it), a
  dot on the latest sample; an `img` with a text alternative. Never the only
  carrier of its number: the value is printed beside it.
- **TimeSeriesChart**: one value axis (never two), one or two series of one
  unit (the second dashed, so identity is not colour alone, with a legend),
  optional shaded spans with their meaning in the legend, an optional
  reference rule (dashed for a target, solid for an ideal), three round value ticks and the span's start, middle and end
  times. A crosshair snaps to the nearest sample and one readout lists every
  series (values first); the plot is focusable and the arrow keys, Home and
  End move the crosshair, Escape hides it. A visually hidden table carries up
  to 24 evenly picked samples.
- **CpuLoadChart**: the [fleet CPU over time](#fleet-cpu-over-time) in the
  strip's CPU tile (10 px) and the dialog's Fleet CPU indicator (96 px, with
  an axis beside it): the average a 1.5 px line with a latest-sample dot, the
  highest and lowest 1 px lines at 55 % (the lowest dashed), the ideal a thin `--text-secondary`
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
- **Anti-aliasing.** The operator, 2026-11-24: "It's quite important for
  both the lines and this filled areas to be properly anti-aliased in order
  to look their best". Every line and area is an SVG path drawn with the
  browser's anti-aliasing; no chart sets `shape-rendering="crispEdges"`
  (CpuLoadChart sets `geometricPrecision` explicitly, the others use the
  default `auto`, which anti-aliases too). Strokes are
  `vector-effect="non-scaling-stroke"` with round joins and caps, so a plot
  stretched to its tile (`preserveAspectRatio="none"`) keeps its 1.5 px line,
  and the latest-sample dot is a zero-length round-capped line so it stays
  round. CpuProfile measures its box in CSS pixels and centres each machine
  column on a half pixel.
- **Curves.** Rates (tokens per second, CPU loads) are **monotone cubic
  curves** (Fritsch–Carlson, `smooth` in `series-geometry.ts`): they pass
  through every sample and never overshoot between two, so a rate never
  appears to dip below zero or peak above what was measured. Counts
  (sessions working and waiting) stay step lines, because a count holds
  until it changes.
- **Crisp rules.** A 1 px horizontal or vertical rule (a target, the ideal,
  a grid line, the crosshair) is placed so it covers whole device pixels
  (`crispPosition`): at a device-pixel ratio of 1 on a half pixel (10.5), at
  2 on any half CSS pixel. The position snapped is where the rule lands on
  the screen: every plot measures the fraction of a pixel its drawing starts
  at (a plot centred in a tile often starts at 10.4 px), and a stretched plot
  (Sparkline, CpuLoadChart) also its rendered height, since its user units
  are not pixels. Measured in the dialog's stories: every rule's centre at
  _n_ + 0.5 device pixels at a ratio of 1 and on a whole device pixel at 2. Curves and areas are left anti-aliased: snapping them would bend
  them.
- **Device-pixel ratio.** Nothing is sized to the ratio, because nothing
  needs to be: SVG is vector, and the browser rasterizes it at the screen's
  ratio, so a plot is as sharp at 2× as at 1× without a larger backing store
  (that is a canvas's concern, and no chart here uses a canvas). The ratio
  enters only in the snapping of rules, read when a rule is placed; a window
  moved to a screen of another ratio re-snaps at its next resize or rescale,
  and until then a rule can be half a device pixel off, softened, never
  misplaced.
- **Small multiples** for many entities (executors, accounts): one row each,
  name, a sparkline on a shared scale, the latest value. A reference rule
  (the ideal, an account's limit) is drawn faint (35 %) under the series,
  so a row running a few percent off it (a machine at 64 % against the
  75 % ideal, 16 px of plot) keeps both visible instead of one grey line. No categorical
  palette is needed, and a ninth entity is one more row.
- **Colours are tokens only**: series in `--brand-primary` and
  `--text-secondary`, grid and baseline `--border-default`, reference `--text-muted`,
  shaded spans `--status-waiting` tint, text in text tokens. Dark and light
  (and any further theme) follow the tokens.

## Accessibility

- The strip's name and every sparkline's name carry their values; the dialog's
  plots have hidden tables; each capacity row is a button named "Ready work: 6
  sessions, the bottleneck. Show the backlog details"; the focused
  indicator's panel is named and outlined, not only coloured.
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
- **The operator's numbers** (unit): attention and answers summed over a
  window (pasting not counted, gaze flagged), the near-practical-limit rule
  and each condition failing alone, the healthy load scaled to the span; the
  `limit` simulation reaching the state.
- **The dialog** (component tests): the CPU pager switching views and a bar
  read by keyboard (hostname, load, busy, pressure, cores), the choice saved
  as `ui.fleet.cpuView`; the "You" numbers over 7 days and the activity
  group opened on demand with its span switch.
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
  bottleneck's cases (`bottleneck-balanced`, `-operator`, `-two`, `-unknown`,
  `-zero`), the dialog opened from each tile (`dialog-from-sessions`,
  `-burn`, `-cpu`), the dialog over the simulated fleet live
  (`dialog-simulated`), on a server of today (`dialog-simulated-today`) and
  near the practical limit (`dialog-near-limit`, the `limit` scenario), and
  `strip-fits`, in the `dark` and
  `light` themes and one further theme of the registry, for the visual review
  ([left-sidebar.md § 9](../Design-System/WebUI/left-sidebar.md#9-review-groups-and-captures)).
- **Tray**: Fleet-Popup.md's testing strategy, rendering every scenario of
  the [fixtures](fixtures/README.md), plus a capacity row opening the app on
  that drill-down and an indicator opening the dialog with it in focus.
