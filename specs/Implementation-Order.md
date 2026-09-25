---
title: Implementation Order — Manager-Prevents-Halts Campaign
status: Draft
last_updated: 2026-06-30
---

# Implementation Order — Manager-Prevents-Halts Campaign

## Summary

This document records the recommended cross-initiative implementation order for the
session-analytics / Manager-decision-making campaign. The optimization target is the
**shortest path to a working Manager Agent that prevents halts** — and to that halt being
**objectively counted** by the prevented-halts metric.

The plan spans several milestone files; this is the authoritative sequencing across them:

- [`Session-Lifecycle.milestones.org`](../milestones/Session-Lifecycle.milestones.org) (SL)
- [`Manager-Decision-Making.milestones.org`](../milestones/Manager-Decision-Making.milestones.org) (MDM)
- [`Session-Analytics.milestones.org`](../milestones/Session-Analytics.milestones.org) (SA)
- [`Authoritative-Requirements.milestones.org`](../milestones/Authoritative-Requirements.milestones.org) (AR)
- [`Agent-Question-Automation.milestones.org`](../milestones/Agent-Question-Automation.milestones.org) (AQA)
- [`Agent-Request-Fixtures.milestones.org`](../milestones/Agent-Request-Fixtures.milestones.org) (ARF)
- [`Session-Leadership-Migration.milestones.org`](../milestones/Session-Leadership-Migration.milestones.org)
- [`Platform-Analytics.milestones.org`](../platform/specs/Platform-Analytics.milestones.org) (platform repo)

## Two ideas that compress the schedule

1. **The Manager actually prevents a halt at `MDM M1`** (Decision Delivery via the Session
   Abstraction). `SA M1` + `MDM M4` are what make that halt **counted**. Everything else is
   either a prerequisite for those or a later enhancement.
2. **Lead with the cheapest halt form.** [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md)
   counts _both_ "answer a blocked question" and "turn-end continue/steer" as prevented halts.
   The continue/steer form needs **no** question-automation plumbing — only Session delivery
   plus detecting a session idle awaiting direction. So the entire AQA/ARF track stays **off**
   the critical path for the first working prevented halt.

After `SL M3`, two tracks run **logically in parallel** (a Manager track and an Analytics
track) and converge at the counting step. (Execution of this campaign is nonetheless performed
**one milestone at a time** — see Process below.)

## Phased order

### Phase 1 — Session foundations

1. `SL M0` — Session State Model & Store (unblocks everything)
2. `SL M3` — Session Lifecycle Events incl. `SessionResumed` (only needs `SL M0`)
3. `SL M1` — Unified Delivery Routing
4. `SL M2` — Resume-from-Dormant Continuation

### Phase 2 — Minimal halt-preventing Manager (the tracer bullet)

5. `MDM M0` — Manager Decision Framework (needs `SL M3`)
6. `MDM M1` — Decision Delivery via the Session Abstraction (needs `MDM M0` + `SL M1` + `SL M2`)
   → **the Manager now prevents halts behaviorally**, via turn-end continue/steer.

### Phase 3 — Make it counted and visible

`SA M0` may begin during Phase 2 — it depends only on `SL M3`.

7. `SA M0` — Analytics Foundation & Metric Collection
8. `SA M1` — Prevented-Halts Metric & Source Events (needs `MDM M1`)
9. `MDM M4` — Manager Continuation Counted as a Prevented Halt (needs `MDM M1` + `SA M1`)
   → **closes the loop: the count is real.**
10. `SA M3` — Session-Viewer Indicators & Changes Modal (TUI) — first user-visible payoff.
    Note: as written `SA M3` also depends on `SA M2` because it bundles the
    "N changes recorded · S MB" modal. **If the "N halts prevented" indicator is wanted before
    the disk work, split `SA M3`** so the indicator ships on `SA M1` alone.

### Phase 4 — Make the decisions trustworthy / autonomous

11. `AR M0` — Capture Authoritative Requirements & Provenance (Manager reads developer files)
12. `MDM M2` — Autonomy Bias & Time-Curve
13. `MDM M3` — Research-Backed Recommendations

### Phase 5 — Broaden the halt-prevention surface

14. `ARF M0–M2` → `AQA M0–M2` → `AQA M3` (multi-session Manager-reply integration tests) —
    adds the _answer-a-blocked-question_ form of prevented halt.
15. `MDM M5` — Channel Prompt Wiring & Personal-Assistant Role.
16. Non-Manager source events in `SA M1` (credential rotation, rate-limit absorb, dispatcher
    restart) are independent and can slot in anytime — they yield prevented-halt counts even
    before the Manager work lands.

### Phase 6 — Remaining analytics / UX & adjacent features (defer)

`SA M2`, `SA M4`, `SA M5`, `Session-Leadership-Migration` (switch-os), and `Platform-Analytics`.

## Critical path, distilled

`SL M0 → SL M3 → MDM M0 → MDM M1` (with `SL M1 → SL M2` feeding `MDM M1`) yields a **working
halt-preventing Manager**. Add `SA M0 → SA M1 → MDM M4` to make it **counted**, and split
`SA M3` for the visible "N halts prevented" indicator. That is 6–7 milestones to a
demonstrable, measured prevented halt — with question-automation, autonomy-bias, channels, and
disk/UX tracks all deferred behind it.

## Process

This campaign is implemented **strictly one milestone at a time**:

- An **implementation agent** implements a single milestone against its milestone file and the
  linked spec, follows [`Designing-Automated-Tests.md`](../docs/contributors/Designing-Automated-Tests.md),
  and updates the milestone status file on completion. It does **not** commit.
- A **review agent** then verifies the required automated tests are properly implemented and
  passing, that there are no regressions in the full test suite, and that the status update is
  correct. It does **not** accept weakened, ignored, or skipped tests. Only after confirming a
  fix with no regressions does the review agent make the git commit (one commit per fix).
- Only one agent edits the working copy at a time; agents are never run in parallel.
