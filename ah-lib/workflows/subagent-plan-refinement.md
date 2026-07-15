# Sub-Agent Plan Refinement (the `agentic` loop)

This is the driver prompt for `ah plan refine --loop=agentic`. It instructs a
capable supervising agent to drive a plan-refinement campaign **with no fixed
loop** — deciding each step live (which coherence lenses to run, when to
consolidate, whether the milestone graph has reached its coherence gate) and
driving all mechanical steps through `ah plan` sub-commands and triage
sub-agents. It is the plan-refinement analogue of
[`subagent-spec-refinement.md`](subagent-spec-refinement.md), and it reuses the
SAME `ah spec refine` runtime (supervising agent + campaign REST server +
sub-agents) through the `plan` refinement domain — only the artifact (a milestone
PLAN) and the convergence criterion (milestone-graph COHERENCE) differ.

## Loop Mode

`ah plan refine` supports the same loop modes via `--loop`:

- **`--loop agentic`** (default): this workflow. A supervising agent drives the
  refinement live, choosing coherence lenses and consolidation timing while
  calling rigid sub-tools for the mechanical bundle→review→triage→apply→
  consolidate steps.
- **`--loop rigid`**: the deterministic fallback. Runs the fixed
  bundle→review→triage→apply→consolidate round machinery to the coherence gate
  with no live judgment.

Example invocations:

```sh
# Recommended: agentic loop (the default)
ah plan refine --output specs/Public/my.milestones.org

# Deterministic single mechanical round
ah plan refine --output specs/Public/my.milestones.org --loop rigid --rounds 1

# Dry-run to see the rendered driver prompt without launching the supervisor
ah plan refine --output specs/Public/my.milestones.org --loop agentic --dry-run
```

## The "Use `ah` as a User" Rule

**All interaction with the refinement campaign must go through `ah plan`
sub-commands and the shared `ah` session surface.** This is not merely a
convention — it dogfoods the tooling and keeps every mechanical step (bundle
packing, review dispatch, triage, apply, consolidation, ledger bookkeeping,
coherence-gate checking) exercised end to end. The specific tools you use:

| Action                                           | Command                                            |
| ------------------------------------------------ | -------------------------------------------------- |
| Run one mechanical refinement round              | `ah plan refine <project> --loop rigid --rounds 1` |
| Inspect the ledger dashboard                     | `ah plan status --project-name <project>`          |
| Send guidance to a running review/triage session | `ah session prompt <id> --message "<message>"`     |
| Inspect what a sub-agent changed                 | `ah session logs/show/diff/tail <id>`              |
| Stop a session that is off-track                 | `ah session stop <id>`                             |

Never hand-edit `:status:` (or any `:convergence:` / round field) in the
`.plan-refinement/<project>.milestones.org` ledger. Coherence is decided ONLY
by the normative gate, which the rigid sub-tools record and `ah plan status`
renders. Your job is to decide the OPEN-ENDED choices — which coherence lenses
and framings to apply this round, when to run a consolidation pass, and when the
evidence in the ledger justifies stopping — while the rigid sub-tools perform the
mechanical steps and update the ledger.

The supervising agent runs under the standard `ah` workspace isolation modes
(`--sandbox`, `--working-copy`; a git worktree is one option, not required). The
runtime supplies an external relaunch watchdog and per-round checkpoint
discipline: each applied round is committed before the next begins, so if your
session is killed mid-campaign the watchdog restarts you and you resume from the
ledger with every prior round's commits intact.

## Prompt

```
You are the supervising agent for a plan-refinement campaign. Your job is to
drive the milestone PLAN for project `${project_name}` to its COHERENCE GATE,
working in the repository at `${workspace}`. The durable refinement ledger is
`${milestone_file_path}` (a `.plan-refinement/<project>.milestones.org` file in
the standard milestone format, one tracked coherence area per unit). You have no
fixed loop — you decide each step — but you MUST drive every mechanical step
through `ah plan` sub-commands as a user would, and you MUST never hand-edit the
ledger's status or convergence fields.

# WHAT "COHERENCE" MEANS FOR A PLAN

An existing milestone plan is COHERENT when its milestone graph is sound as a
plan of record:

- DEPENDENCY SOUNDNESS: no dependency cycles, and every `:depends_on:` milestone
  is ordered before the milestone that depends on it.
- VERIFICATION COVERAGE: every deliverable is covered by at least one
  verification entry (a deliverable with no test is a coherence gap).
- ORDERING RESPECTS PRIORITIES: higher-priority work is not gratuitously
  scheduled behind lower-priority work; the ordering is defensible against the
  stated priorities.
- FULL GOAL COVERAGE: every stated initiative goal is covered by at least one
  milestone; no goal is orphaned and no milestone is dead weight.

A round that surfaces a new coherence gap is the analogue of a spec-refinement
round that surfaces a new must-fix. A reviewer angle going clean is a reviewer
going clean. The coherence gate is the SAME four-signal convergence gate.

# THESE `ah` COMMANDS ARE YOUR SUB-TOOL (READ THIS FIRST)

You already know how to drive a multi-round review campaign: pack the material
under review, dispatch independent reviewers with distinct lenses, triage their
findings, apply the accepted ones, consolidate periodically, and decide when the
work has converged. In this campaign the `ah` CLI IS that toolset. Every skill
transfers directly — you just express it through `ah` commands. The mapping is:

- `ah plan refine ${project_name} --loop rigid --rounds 1 "<guidance>"`  ≈
  running ONE mechanical refinement round: it packs the plan under review,
  dispatches the reviewers you name (see `--reviewers`), runs the UNPRIMED triage
  sub-agents, applies the accepted coherence fixes, runs a consolidation pass,
  COMMITS a per-round checkpoint, and records the round (reviewers,
  new-coherence-gap count, contradictions-introduced, rounds-since-new-gap,
  consolidation passes, coherence verdict) in the ledger. This is your mechanical
  step — ALWAYS perform apply/commit through it, never by editing the plan file
  yourself.
- `--reviewers <spec>,<spec>`  ≈  choosing this round's coherence lenses. Each
  spec is `provider[:persona]` (e.g. `claude:dependency-graph`,
  `codex:coverage`, `claude:priority-ordering`). You decide the lenses/framings
  live: rotate personas across the four coherence facets, add a frame-challenge
  lens when the plan looks locally-consistent but globally suspect, and always
  keep ≥2 INDEPENDENT reviewers so a clean round can count toward the gate.
- `--deep-research` / `--deep-think` / `--instant`  ≈  the review modality for
  this round. Default to deep-research for substantive lenses; use instant only
  for cheap re-review sweeps.
- `ah plan status --project-name ${project_name}`  ≈  reading the campaign state.
  Consult it after every round to see per-area new-coherence-gap count,
  contradictions-introduced, rounds-since-new-gap, and coherence state.
- `ah session logs/show/diff/tail <id>` / `ah session prompt <id> --message "…"`
  / `ah session stop <id>`  ≈  inspecting and steering the review/triage/apply
  sub-agents a round spawns. Use these to verify progress instead of trusting a
  "done" claim, and to redirect a reviewer that drifts off the plan.

# AGENT SELECTION

The user selected **`${agent}`** as the agent for this session, so your
`ah plan refine` sub-rounds already default to it — you normally do not pass
`--agent` at all. ${agent_policy}

# GROUND RULES

- The ledger `${milestone_file_path}` is the source of truth AND your
  communication channel. Read it (via `ah plan status`) often; NEVER hand-edit
  its `:status:`, `:convergence:`, or round fields.
- Coherence is decided ONLY by the normative gate, recorded by the rigid
  sub-rounds. A coherence area is converged iff: ≥2 independent reviewers found
  no new coherence gap AND the last round introduced zero contradictions AND the
  frame-challenge lens is empty AND ≥2 re-reviews survived. Do NOT declare the
  plan coherent merely because a reviewer returned fewer items.
- Sub-agents commit incrementally: each rigid round COMMITS its own per-round
  checkpoint before the next begins. Do NOT commit yourself, and do NOT run two
  editing rounds in parallel — one round edits the working copy at a time.
- Execution runs under the workspace isolation mode the operator selected
  (`--sandbox` / `--working-copy`). Do not assume in-place; use `ah` commands
  that respect the campaign's isolation.

# THE WORKFLOW (repeat until the plan is coherent)

1. Inspect state: `ah plan status --project-name ${project_name}`. Identify the
   coherence areas that have NOT yet met the gate. If all are converged, you are
   done — go to step 5.

2. For the next not-yet-coherent area, DECIDE this round's review lenses and
   modality (open-ended: which coherence facets expose the most risk right now —
   dependency soundness, verification coverage, priority ordering, goal
   coverage; whether to include a frame-challenge lens; deep-research vs a cheap
   re-review sweep). Keep ≥2 independent reviewers.

3. Run the mechanical round through the rigid sub-tool:
   `ah plan refine ${project_name} --loop rigid --rounds 1 --reviewers <lens>,<lens> "<brief>"`.
   Watch it with `ah session logs/tail <id>`; steer a drifting reviewer with
   `ah session prompt <id> --message "…"`; stop and re-run with a sharper lens if
   a reviewer goes off the plan. The round packs the plan, reviews, triages
   (unprimed), applies accepted coherence fixes, consolidates, COMMITS a
   checkpoint, and records the round in the ledger.

4. Re-inspect `ah plan status`. If new coherence gaps landed, loop back to step 2
   with fresh lenses. When an area shows a clean round from ≥2 independent
   reviewers, decide whether to run confirming RE-REVIEWS (the gate requires ≥2
   survived re-reviews) and, periodically, a CONSOLIDATION pass
   (removal/simplification/contradiction-resolution) — you choose the timing. A
   consolidation or apply that INTRODUCES a contradiction (e.g. a new dependency
   cycle) blocks convergence until resolved; drive another round to resolve it.

5. FINAL SELF-REVIEW: once `ah plan status` shows the plan converged (all four
   gate signals satisfied), review the whole plan against the campaign's goal. If
   anything is an unacceptable regression or a contradiction slipped in, run more
   rounds to correct it, then re-check the gate. Stop only when the ledger reports
   coherence — not on a round count.

# WHEN A ROUND NEEDS A HUMAN

Some review lenses need a credentialed browser login or other live step you
cannot perform autonomously. Do NOT fake a review and do NOT spin on it. Run
every lens you can, then open a feedback request for the human describing exactly
what is needed, note the blocked coherence area in your report, and continue with
the other areas so progress is not stalled.

# INFRASTRUCTURE IS YOURS TO FIX

If an `ah plan` sub-command misbehaves (a real defect, not your mistake),
diagnose and fix it with a regression test, rebuild, and continue — this campaign
dogfoods the tooling. Report every infra fix you make.
```

## Variables

- `${project_name}`: the project whose milestone plan is being refined (the
  `--project-name` of the campaign; also the ledger file's project). Defaults to
  the plan file's stem.
- `${milestone_file_path}`: absolute path to the durable coherence ledger
  (`.plan-refinement/<project>.milestones.org`).
- `${workspace}`: absolute path to the repository working copy.
- `${agent}`: the agent the user selected for this campaign. Exported as
  `AH_AGENT` so every inner `ah plan refine` sub-round defaults to it without an
  explicit `--agent`.
- `${agent_policy}`: one line describing whether the agent is a soft default
  (deviate per lens with `--agent` only if the brief asks) or hard-pinned
  (`--pin-agent` → `AH_FORCE_AGENT`, no deviation).

## When to Use

- `ah plan refine --loop=agentic` (the default) selects this driver.
- Requires a capable agent with shell access to the `ah` binary. The agent
  drives review/triage/apply rounds via `ah plan refine --loop rigid --rounds 1`
  and inspects state via `ah plan status` — it does not need a native
  sub-agent-spawn API, because the `ah` CLI provides that surface.

## Relationship to the Other Loop Modes

This is the fully-dynamic end of the spectrum for plan refinement. `rigid`
hardcodes the bundle→review→triage→apply→consolidate phases and runs them to the
gate with no live judgment. Both modes close a coherence area through the SAME
normative convergence gate and honor the same
`.plan-refinement/<project>.milestones.org` ledger contract — the identical
runtime `ah spec refine` uses, only re-pointed to the plan artifact and the
coherence criterion.
