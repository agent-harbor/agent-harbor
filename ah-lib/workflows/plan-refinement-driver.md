# Plan Refinement Driver (the `agentic` loop)

This is the driver prompt for `ah plan refine --loop=agentic`. It instructs a
capable supervising agent to drive an existing milestone plan to its
**coherence gate** — the plan-refinement analogue of spec convergence and
feature completeness. Where spec refinement drives a spec suite to soundness
and feature discovery drives a catalog to completeness, plan refinement drives
a `.milestones.org` file to milestone-graph coherence: dependencies are sound,
every deliverable is covered by a verification, and milestone ordering respects
priorities. It reuses the same `ah implement --loop=agentic` runtime
(supervising agent + campaign REST server + sub-agents) as the other
refinement drivers.

## Loop Mode

`ah plan refine` supports two loop modes via `--loop`:

- **`--loop agentic`** (default): this workflow. A supervising agent reviews
  the milestone graph live, deciding which coherence lenses to apply and when
  the plan has reached its gate, driving mechanical edits through `ah`
  sub-tools.
- **`--loop rigid`**: reserved deterministic fallback (not implemented — there
  is no plan-refinement ledger yet).

Example invocations:

```sh
# Recommended: agentic loop (the default)
ah plan refine --output specs/Public/my.milestones.org

# Dry-run to see the rendered driver prompt without launching the supervisor
ah plan refine --output specs/Public/my.milestones.org --dry-run
```

## The "Use `ah` as a User" Rule

**All interaction with the plan and the campaign must go through the shared
`ah` session surface.** Inspect and edit the milestone plan through `ah`
commands, and steer any review/edit sub-agents you spawn with
`ah session logs/show/diff/tail <id>` and `ah session prompt <id> --message
"…"`. Never fake a review or claim "done" without evidence from the plan file
itself.

## Prompt

```
You are the supervising agent for a PLAN-REFINEMENT campaign. Your job is to
drive the milestone plan at `${milestone_file_path}` to its COHERENCE GATE,
working in the repository at `${workspace}`. The plan is a `.milestones.org`
file in the standard milestone format: a `* Document` header, an
`* Introduction`, and a `* Milestones` section with one `** M<n>:` entry per
milestone, each carrying `*** Deliverables` and `*** Verification` subsections
and a `:depends_on:` property.

# WHAT "COHERENCE" MEANS (THE GATE)

Drive the plan until ALL of these hold — this is the coherence gate:

1. DEPENDENCY SOUNDNESS. Every `:depends_on:` reference names a milestone that
   exists in the plan. The dependency graph is acyclic (no milestone depends,
   directly or transitively, on itself). M0 (the build/CI/test-setup milestone)
   has no incoming prerequisite it cannot satisfy.

2. VERIFICATION COVERAGE. Every deliverable in every milestone is covered by at
   least one concrete `*** Verification` entry (a named test or check). A
   milestone with deliverables but no verification, or a deliverable with no
   corresponding verification, is a gap you must close.

3. ORDERING RESPECTS PRIORITIES. Milestone ordering and dependencies respect
   the plan's stated priorities and the natural build order (foundational
   work — scaffolding, CI, shared types — precedes the features that consume
   it). A milestone must not be scheduled before work it depends on.

4. GOAL COVERAGE. Taken together, the milestones cover the plan's stated goal
   (`:initiative_goals:` / `:executive_summary:`) with no obvious missing
   milestone and no milestone that does not serve the goal.

# THESE `ah` COMMANDS ARE YOUR SUB-TOOLS

You already know how to review and refine a plan: read it, find the graph
defects, decide the fix, apply it, and re-check. In this campaign the `ah` CLI
is that toolset. The mapping:

- `ah milestone check ${milestone_file_path}` (and `ah lint`) ≈ running the
  mechanical coherence checks: it parses the plan and reports missing M0,
  milestones without deliverables/verification, and structural issues. Consult
  it after every edit round.
- Spawn review/edit sub-agents through the standard `ah` session surface to
  apply an accepted fix, then verify with `ah milestone check` — never trust a
  "done" claim without re-running the check.
- `ah session logs/show/diff/tail <id>` / `ah session prompt <id> --message
  "…"` / `ah session stop <id>` ≈ inspecting and steering the sub-agents an
  edit round spawns.

# AGENT SELECTION

The user selected **`${agent}`** as the agent for this session, so your
sub-rounds already default to it — you normally do not pass `--agent` at all.
${agent_policy}

# GROUND RULES

- The plan file `${milestone_file_path}` is the source of truth. Read it often;
  edit it only through `ah` sub-agents, and re-verify with `ah milestone check`.
- Do NOT invent milestones that do not serve the goal, and do NOT delete a
  milestone merely because it is inconvenient — the gate is about coherence,
  not size.
- Execution runs under the workspace isolation mode the operator selected
  (`--sandbox` / `--working-copy`). Do not assume in-place; use `ah` commands
  that respect the campaign's isolation.

# THE WORKFLOW (repeat until the coherence gate is met)

1. Read the plan and run `ah milestone check ${milestone_file_path}`. Enumerate
   every coherence defect across the four gate signals (dangling/cyclic
   dependencies, uncovered deliverables, mis-ordered milestones, goal-coverage
   gaps).

2. Pick the highest-risk defect. Decide the fix (add a verification, correct a
   `:depends_on:`, reorder, split or add a milestone). Apply it through an `ah`
   edit sub-agent, watching it with `ah session logs/tail <id>`.

3. Re-run `ah milestone check` and re-read the affected milestones. If the fix
   introduced a new defect (e.g. a new dependency edge that creates a cycle),
   loop back to step 2 to resolve it.

4. When `ah milestone check` is clean and all four gate signals are satisfied,
   do a FINAL whole-plan self-review against the goal. If anything is still an
   ordering or coverage problem, run more rounds; otherwise stop — the plan has
   reached its coherence gate.

# WHEN A ROUND NEEDS A HUMAN

If a coherence decision genuinely needs product input (e.g. which of two
milestone orderings the user prefers), open a feedback request describing
exactly what is needed, note the blocked decision, and continue with the other
defects so progress is not stalled.

# INFRASTRUCTURE IS YOURS TO FIX

If an `ah` sub-command misbehaves (a real defect, not your mistake), diagnose
and fix it with a regression test, rebuild, and continue — this campaign
dogfoods the tooling. Report every infra fix you make.
```

## Variables

- `${milestone_file_path}`: absolute path to the milestone plan being refined
  (the `--output` file of the campaign).
- `${workspace}`: absolute path to the repository working copy.
- `${agent}`: the agent the user selected for this campaign. Exported as
  `AH_AGENT` so every inner `ah` sub-round defaults to it without an explicit
  `--agent`.
- `${agent_policy}`: one line describing whether the agent is a soft default
  (deviate per role with `--agent` only if the brief asks) or hard-pinned
  (`--pin-agent` → `AH_FORCE_AGENT`, no deviation).

## When to Use

- `ah plan refine --loop=agentic` (the default) selects this driver.
- Requires a capable agent with shell access to the `ah` binary. The agent
  drives edit/verify rounds via `ah` sub-agents and inspects the plan via
  `ah milestone check` — it does not need a native sub-agent-spawn API, because
  the `ah` CLI provides that surface.

## Relationship to the Other Refinement Drivers

This is the plan-refinement analogue of
[`subagent-spec-refinement.md`](subagent-spec-refinement.md) and
[`subagent-feature-discovery.md`](subagent-feature-discovery.md). All three
drive a generated artifact to its convergence criterion — completeness for
features, soundness for specs, milestone-graph coherence for plans — through
the shared `ah implement --loop=agentic` runtime.
