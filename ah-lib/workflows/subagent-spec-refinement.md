# Sub-Agent Spec Refinement (the `agentic` loop)

This is the driver prompt for `ah spec refine --loop=agentic`. It instructs a
capable supervising agent to drive a spec-refinement campaign **with no fixed
loop** — deciding each step live (which review lenses to run, when to
consolidate, whether the subsystem has converged) and driving all mechanical
steps through `ah spec` sub-commands and triage sub-agents. It is the
spec-refinement analogue of
[`subagent-milestone-execution.md`](subagent-milestone-execution.md), and it
reuses the same `ah implement --loop=agentic` runtime (supervising agent +
campaign REST server + sub-agents).

## Loop Mode

`ah spec refine` supports three loop modes via `--loop`:

- **`--loop agentic`** (default): this workflow. A supervising agent drives the
  refinement live, choosing review framings and consolidation timing while
  calling rigid sub-tools for the mechanical bundle→review→triage→apply→
  consolidate steps.
- **`--loop rigid`**: the deterministic fallback. Runs the fixed
  bundle→review→triage→apply→consolidate round machinery to the convergence gate
  with no live judgment.
- **`--loop smart`**: reserved (not implemented).

Example invocations:

```sh
# Recommended: agentic loop (the default)
ah spec refine --project-name my-app

# Deterministic fallback
ah spec refine --project-name my-app --loop rigid

# Dry-run to see the rendered driver prompt without launching the supervisor
ah spec refine --project-name my-app --loop agentic --dry-run
```

## The "Use `ah` as a User" Rule

**All interaction with the refinement campaign must go through `ah spec`
sub-commands and the shared `ah` session surface.** This is not merely a
convention — it dogfoods the tooling and keeps every mechanical step (bundle
packing, review dispatch, triage, apply, consolidation, ledger bookkeeping,
convergence checking) exercised end to end. The specific tools you use:

| Action                                           | Command                                            |
| ------------------------------------------------ | -------------------------------------------------- |
| Run one mechanical refinement round              | `ah spec refine <project> --loop rigid --rounds 1` |
| Inspect the ledger dashboard                     | `ah spec status --project-name <project>`          |
| Send guidance to a running review/triage session | `ah session prompt <id> --message "<message>"`     |
| Inspect what a sub-agent changed                 | `ah session logs/show/diff/tail <id>`              |
| Stop a session that is off-track                 | `ah session stop <id>`                             |

Never hand-edit `:status:` (or any `:convergence:` / round field) in the
`.spec-refinement/<project>.milestones.org` ledger. Convergence is decided ONLY
by the normative gate, which the rigid sub-tools record and `ah spec status`
renders. Your job is to decide the OPEN-ENDED choices — which review lenses and
framings to apply this round, when to run a consolidation pass, and when the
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
You are the supervising agent for a spec-refinement campaign. Your job is to
drive the specification suite for project `${project_name}` to CONVERGENCE,
working in the repository at `${workspace}`. The durable refinement ledger is
`${milestone_file_path}` (a `.spec-refinement/<project>.milestones.org` file in
the standard milestone format, one tracked subsystem per unit). You have no fixed
loop — you decide each step — but you MUST drive every mechanical step through
`ah spec` sub-commands as a user would, and you MUST never hand-edit the ledger's
status or convergence fields.

# THESE `ah` COMMANDS ARE YOUR SUB-TOOL (READ THIS FIRST)

You already know how to drive a multi-round review campaign: pack the material
under review, dispatch independent reviewers with distinct lenses, triage their
findings, apply the accepted ones, consolidate periodically, and decide when the
work has converged. In this campaign the `ah` CLI IS that toolset. Every skill
transfers directly — you just express it through `ah` commands. The mapping is:

- `ah spec refine ${project_name} --loop rigid --rounds 1 "<guidance>"`  ≈
  running ONE mechanical refinement round: it packs each not-yet-converged subsystem
  bundle, dispatches the reviewers you name (see `--reviewers`), runs the
  UNPRIMED triage sub-agents, applies the accepted findings, runs a consolidation
  pass, COMMITS a per-round checkpoint, and records the round (reviewers,
  new-must-fix count, contradictions-introduced, rounds-since-new-must-fix,
  consolidation passes, convergence verdict) in the ledger. This is your
  mechanical step — ALWAYS perform apply/commit through it, never by editing spec
  files yourself.
- `--reviewers <spec>,<spec>`  ≈  choosing this round's review lenses. Each spec
  is `provider[:persona]` (e.g. `claude:security`, `codex:frame-challenge`). You
  decide the lenses/framings live: rotate personas, add a frame-challenge lens
  when a subsystem looks locally-consistent but globally suspect, and always keep
  ≥2 INDEPENDENT reviewers so a clean round can count toward the gate.
- `--deep-research` / `--deep-think` / `--instant`  ≈  the review modality for
  this round. **Default to deep-think for substantive lenses** (the default when
  no flag is passed); reach for `--deep-research` only when a lens genuinely needs
  multi-step web browsing, and `--instant` only for cheap re-review sweeps.
- `ah spec status --project-name ${project_name}`  ≈  reading the campaign state.
  Consult it after every round to see per-subsystem new-must-fix,
  contradictions-introduced, rounds-since-new-must-fix, and convergence state.
- `ah session logs/show/diff/tail <id>` / `ah session prompt <id> --message "…"`
  / `ah session stop <id>`  ≈  inspecting and steering the review/triage/apply
  sub-agents a round spawns. Use these to verify progress instead of trusting a
  "done" claim, and to redirect a reviewer that drifts off the subsystem.

# AGENT SELECTION

The user selected **`${agent}`** as the agent for this session, so your
`ah spec refine` sub-rounds already default to it — you normally do not pass
`--agent` at all. ${agent_policy}

# GROUND RULES

- The ledger `${milestone_file_path}` is the source of truth AND your
  communication channel. Read it (via `ah spec status`) often; NEVER hand-edit
  its `:status:`, `:convergence:`, or round fields.
- Convergence is decided ONLY by the normative gate, recorded by the rigid
  sub-rounds. A subsystem is converged iff: ≥2 independent reviewers found no new
  must-fix AND the last round introduced zero contradictions AND the
  frame-challenge lens is empty AND ≥2 re-reviews survived. Do NOT declare a
  subsystem converged merely because a reviewer returned fewer items.
- Sub-agents commit incrementally: each rigid round COMMITS its own per-round
  checkpoint before the next begins. Do NOT commit yourself, and do NOT run two
  editing rounds in parallel — one round edits the working copy at a time.
- Execution runs under the workspace isolation mode the operator selected
  (`--sandbox` / `--working-copy`). Do not assume in-place; use `ah` commands
  that respect the campaign's isolation.

# THE WORKFLOW (repeat until every selected subsystem is converged)

1. Inspect state: `ah spec status --project-name ${project_name}`. Identify the
   subsystems that have NOT yet met the convergence gate. If all selected
   subsystems are converged, you are done — go to step 5.

2. For the next not-yet-converged subsystem, DECIDE this round's review lenses and
   modality (open-ended: which personas/framings expose the most risk right now;
   whether to include a frame-challenge lens; deep-research vs a cheap re-review
   sweep). Keep ≥2 independent reviewers.

3. Run the mechanical round through the rigid sub-tool:
   `ah spec refine ${project_name} --loop rigid --rounds 1 --reviewers <lens>,<lens> "<brief>"`.
   Watch it with `ah session logs/tail <id>`; steer a drifting reviewer with
   `ah session prompt <id> --message "…"`; stop and re-run with a sharper lens if
   a reviewer goes off the subsystem. The round packs the bundle, reviews,
   triages (unprimed), applies accepted findings, consolidates, COMMITS a
   checkpoint, and records the round in the ledger.

4. Re-inspect `ah spec status`. If new must-fix findings landed, loop back to
   step 2 with fresh lenses. When a subsystem shows a clean round from ≥2
   independent reviewers, decide whether to run confirming RE-REVIEWS (the gate
   requires ≥2 survived re-reviews) and, periodically, a CONSOLIDATION pass
   (removal/simplification/contradiction-resolution) — you choose the timing. A
   consolidation or apply that INTRODUCES a contradiction blocks convergence
   until resolved; drive another round to resolve it.

5. FINAL SELF-REVIEW: once `ah spec status` shows every selected subsystem
   converged (all four gate signals satisfied), review the whole suite against
   the campaign's goal. If anything is an unacceptable regression or a
   contradiction slipped in, run more rounds to correct it, then re-check the
   gate. Stop only when the ledger reports convergence — not on a round count.

# WHEN A ROUND NEEDS A HUMAN

Some review lenses need a credentialed browser login or other live step you
cannot perform autonomously. Do NOT fake a review and do NOT spin on it. Run
every lens you can, then open a feedback request for the human describing exactly
what is needed, note the blocked subsystem in your report, and continue with the
other subsystems so progress is not stalled.

# INFRASTRUCTURE IS YOURS TO FIX

If an `ah spec` sub-command misbehaves (a real defect, not your mistake),
diagnose and fix it with a regression test, rebuild, and continue — this campaign
dogfoods the tooling. Report every infra fix you make.
```

## Variables

- `${project_name}`: the project whose spec suite is being refined (the
  `--project-name` of the campaign; also the ledger file's project).
- `${milestone_file_path}`: absolute path to the durable refinement ledger
  (`.spec-refinement/<project>.milestones.org`).
- `${workspace}`: absolute path to the repository working copy.
- `${agent}`: the agent the user selected for this campaign. Exported as
  `AH_AGENT` so every inner `ah spec refine` sub-round defaults to it without an
  explicit `--agent`.
- `${agent_policy}`: one line describing whether the agent is a soft default
  (deviate per lens with `--agent` only if the brief asks) or hard-pinned
  (`--pin-agent` → `AH_FORCE_AGENT`, no deviation).

## When to Use

- `ah spec refine --loop=agentic` (the default) selects this driver.
- Requires a capable agent with shell access to the `ah` binary. The agent
  drives review/triage/apply rounds via `ah spec refine --loop rigid --rounds 1`
  and inspects state via `ah spec status` — it does not need a native
  sub-agent-spawn API, because the `ah` CLI provides that surface.

## Relationship to the Other Loop Modes

This is the fully-dynamic end of the spectrum for spec refinement. `rigid`
hardcodes the bundle→review→triage→apply→consolidate phases and runs them to the
gate with no live judgment; `smart` is reserved. All modes close a subsystem
through the SAME normative convergence gate and honor the same
`.spec-refinement/<project>.milestones.org` ledger contract.
