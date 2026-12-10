# Iterative Planning (`ah plan`)

This document specifies the `ah plan` command — a workflow that produces a
milestone file from a free-form goal through one or more rounds of
independent review. The pattern backing it is documented in
`ah-lib/guides/Iterative-Planning-Pattern.md`; this spec defines the user-
facing CLI surface, the REST integration, and the workflow-command
mechanics.

## Command shape (`new` / `refine`)

`ah plan` follows the same lifecycle shape as `ah spec` and `ah research`
(see [CLI.md §Uniform command shape](CLI.md#9a-ai-ask--research-ah-bundle-ah-ask-ah-research-ah-spec-ah-plan-ah-implement)):

- **`ah plan new`** — generation: produce a `.milestones.org` from a goal (and
  optional specs/features). This is the prompt-generator surface described below.
  Bare `ah plan [GOAL]` is a shortcut for `ah plan new`.
- **`ah plan refine`** — drive an _existing_ plan to its convergence gate (the
  plan's convergence criterion is milestone-graph coherence: dependencies sound,
  every deliverable covered by a verification, ordering respects priorities).
  Like `ah spec refine` / `ah research refine`, it is a first-class agentic
  campaign reusing the `ah implement --loop agentic` runtime and is resumable via
  a durable ledger.

The `--iterations {1|auto|N}` knob (below) is the backward-compatible shorthand
that spans both: `1` == `new` only (draft, no refine); `auto` == generate then
refine to the gate (`--loop agentic --until-converged`); `N` == generate then
`--rounds N` refine rounds. Refinement shares the standard `--loop`,
`--until-converged`/`--rounds`, and workspace-isolation knobs.

## Surfaces

`ah plan` is reachable through three equivalent surfaces; all three end up
producing the same REST request to the agent-harbor backend.

- **CLI**: `ah plan [GOAL] [FLAGS]` (bare form == `ah plan new`)
- **TUI dashboard**: a "Plan" action that posts the same request
- **Web UI**: a "Plan" affordance in the task-creation flow
- **Task description**: a `/plan` workflow command embedded in any task
  description (see Workflow-command integration below)

## CLI invocation

### With a goal argument

```
ah plan "Add per-tenant Postgres sharding to the billing service"
```

The goal text is used verbatim as the planning input. The output milestone
file lands at the path computed from the goal (see "Output path" below)
unless `--output` overrides it.

### Without a goal argument

```
ah plan
```

`$EDITOR` opens with a template (see "Editor template" below). The user
writes the goal in free-form prose, saves, and exits. An empty goal
aborts.

The editor flow mirrors `ah task` exactly so the user experience is
consistent.

## Flags

| Flag                        | Default            | Description                                                                                                                                                                                           |
| --------------------------- | ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--iterations {1\|auto\|N}` | `auto`             | Iteration policy. `1` = draft only, no review. `auto` = generate, then refine until the plan passes its coherence gate. `N` = exactly N review-and-fix cycles followed by one final review-only pass. |
| `--output PATH`             | inferred           | Where to write the milestone file. See "Output path" below.                                                                                                                                           |
| `--directory DIR`           | `milestones`       | When `--output` is not given, the directory the inferred path falls under.                                                                                                                            |
| `--related-spec PATH`       | none, repeatable   | Spec file(s) the planner should treat as pre-identified relevant context. The discovery phase still runs, but these are reported as already in-scope.                                                 |
| `--from-spec PATH`          | none               | Treat the given specification document as the primary planning source. The planner derives the milestone file from this document plus its discovery findings.                                         |
| `--service NAME`            | configured default | Which LLM provider runs the planning agent. See `ah-cli/src/provider_discovery.rs`.                                                                                                                   |
| `--no-final-review`         | off                | In `auto` and `<N>` modes, skip the final review-only pass. Reduces token cost; loses the safety net for the last fix batch.                                                                          |
| `--dry-run`                 | off                | Parse flags, infer the output path, and exit without launching the agent. Useful for verifying the inferred path.                                                                                     |

The `--iterations` flag accepts:

- The literal string `1` — equivalent to "draft only, no review"
- The literal string `auto` — generate, then refine until the plan passes its
  coherence gate ([Command shape](#command-shape-new--refine))
- Any positive integer — exactly N review-and-fix cycles plus one final
  review-only pass

The string `0` is rejected. There is no separate cap flag: a capped run is
`N`.

## Output path

When `--output` is not given, the output path is:

```
<--directory>/<inferred-name>.milestones.org
```

where `<inferred-name>` is derived from the goal:

1. Strip leading verb phrases ("Add", "Implement", "Introduce", "Build",
   "Plan", "Design")
2. Take the first 4–7 substantive words
3. Convert to kebab-case
4. Truncate to 60 characters

Example: goal `"Implement per-tenant Postgres sharding for the billing
service"` infers `per-tenant-postgres-sharding-billing.milestones.org`.

When the inferred path would collide with an existing file, `ah plan`
suffixes with `-2`, `-3`, etc. unless `--output` is given.

If the agent decides to record an iteration log alongside the milestone
file, that lands at `<output>.iteration-log.md`. The decision lives in
the agent's prompt instructions, not in the CLI surface.

## Editor template

When `ah plan` is invoked without a goal argument, the editor opens with
this template (modelled on the `ah task` template at
`ah-core/src/editor.rs:18-21`):

```
# Please describe what you want to plan above. Be specific about
# WHAT is being built, not HOW. The planning agent decomposes the
# "how" into milestones.
#
# Example: "Add per-tenant Postgres sharding to the billing service,
# including a directory shard for the tenant registry and the
# observability hooks for the BA-M9 promotion-gate metrics."
#
# An empty prompt aborts.
# Comment lines like this are stripped before processing.
#
# Output goes to:   {{INFERRED_OUTPUT_PATH}}
# Iterations:       {{ITERATIONS}}
```

The `INFERRED_OUTPUT_PATH` placeholder is filled with the path the
command would write to under the current flags; if the goal text doesn't
let the path be inferred (because the goal isn't written yet), the
placeholder shows `<inferred from goal>`. Comment-line stripping uses
the same `process_template` function `ah task` uses.

## Workflow-command integration

`/plan` is registered as a workflow command per
`specs/Workflows.md`. When a task description contains:

```
/plan
Add per-tenant Postgres sharding to the billing service.
```

the workflow processor:

1. Recognises `/plan` at the start of a line
2. Captures the following block until the next workflow command or end of
   description
3. Substitutes the block in place of the `/plan` line with the contents
   of `ah-lib/workflows/iterative-planning/outer-agent.md`, with
   placeholders bound to:
   - `GOAL` ← the captured block
   - `OUTPUT_PATH` ← inferred from the captured block + the
     `output` workflow-command option (see below)
   - `ITERATIONS` ← the `iterations` workflow-command option,
     defaulting to `auto`
   - `MILESTONES_SPEC_PATH` ← `ah-lib/specs/Milestones-Files.md`

The substituted text becomes the `prompt` field of the resulting task,
which the agent reads and acts on. No special REST mode is involved; the
planning workflow is entirely encoded in the prompt.

Workflow-command options follow the syntax in
`specs/Workflows.md`. Supported options:

```
/plan iterations=auto output=specs/X.milestones.org
Goal text here.
```

The full option set mirrors the CLI flags above.

## Loop Driver dispatch

Generation (`ah plan new`) is a _prompt generator_ driving a single agent
invocation; the standard task-launch path applies, no special mode is
required. Refinement (`ah plan refine`) instead runs the shared agentic
campaign runtime — the same `ah implement --loop agentic` supervisor +
per-campaign REST server + resumable ledger that `ah spec refine` and
`ah research refine` use — so an existing plan can be driven to its
coherence gate across resumable rounds.

For **generation**, `ah plan new` builds a `POST /api/v1/tasks` request per
`specs/REST-Service/API.md` with:

- `prompt`: the substituted outer-agent prompt (the agent reads this
  and follows the embedded Phase A–F instructions itself, using its
  built-in tools)
- `taskExecutor.engine`: `"agent-harbor"`
- `manager.autoAnswer`: the resolved `--auto-answer` category set (the
  Manager consent boundary). `ah plan` defaults its engine to `agent-harbor`
  and therefore defaults `--auto-answer` to `all`. The boundary applies even
  to this one-shot generation path: if the agent raises a blocking question,
  the Manager's context is assembled on demand at that point and the boundary
  decides whether it may be answered automatically vs. escalated to a human
  (see [Agent-Question-Automation.md](Agent-Question-Automation.md#answering-policy-the---auto-answer-knob)).

The agent orchestrates Discovery → Draft → Review → Fix → FinalReview →
Report itself, using its built-in Read/Edit/Write/Bash/Task tools. It
decides when to stop iterating per the policy embedded in the prompt
(based on the `--iterations` value): no external loop driver, no REST
sub-session routing, no dispatcher for the `new` path. Under `--iterations
auto` the generation is followed by `ah plan refine --until-converged` on the
plan it produced, so the command ends only when the plan has passed its
coherence gate or the refinement has stopped short of it.

The response shape is the standard `CreateTaskResponse`: a task id, a
session id, and links. The user can subscribe to the task's event
stream to watch the agent's progress.

## Outputs

After a successful session, the working tree contains the milestone
file at the resolved output path. The agent may also produce
auxiliary artefacts (a discovery inventory, notes) if its prompt
instructs it to; those land at paths under the same milestone file's
naming convention.

None of the outputs are committed automatically. The user decides whether
to commit them, modify them further, or discard them. The `ah plan`
command itself does not call `git`.

## Exit codes

- `0` — agent ran to completion and produced the milestone file; under
  `auto`, the plan also passed its coherence gate
- `1` — goal-input error (empty prompt, malformed flags, conflicting
  output paths)
- `3` — agent dispatch failure (LLM provider unreachable, daemon
  rejected the task request)
- `4` — output-path conflict the user did not resolve (a file exists
  at the target path and `--force` was not given)
- `5` — under `auto`, refinement stopped before the plan passed its
  coherence gate; the milestone file is written and the plan-refinement
  ledger (`ah plan status`) lists what the gate still fails on

Anything outside the happy path (the agent aborts mid-session, the
produced milestone is incomplete, the lint pass fails) is the user's
to inspect via the usual task-status surfaces.

## Sub-agent failures

Inside a generation session, the planning agent dispatches discovery and
reviewer sub-agents. One can fail: the provider returns an error, the
network drops, the credentials expire, or the sub-agent ends without a
report. Such a failure is the agent's to handle, as the outer-agent prompt
instructs; a failure to start the planning task itself is exit code `3`
([Exit codes](#exit-codes)). The rules
([Iterative-Planning-Risks.md](Iterative-Planning-Risks.md) R5):

- The agent makes one retry per failed dispatch, two attempts in all.
- A reviewer that fails its retry leaves the round to the other reviewer:
  the agent continues with the surviving reviewer's report and records the
  failure in the iteration log. A round with a failed reviewer is never a
  clean round, and a final review with a failed reviewer has not confirmed
  the file.
- In `N` mode, a round with a failed reviewer is not one of the N
  review-and-fix cycles, since it delivered less than a full review: the
  agent applies the surviving reviewer's findings and dispatches that round
  again as the same round.
- If no reviewer of a round survives its retry, or discovery fails its
  retry, or the draft does not complete, the agent stops and reports the
  session as incomplete in its final summary, without presenting the
  milestone file as a finished plan.

## Behaviour notes

- **Idempotency**: re-running `ah plan` with the same goal and the same
  flags against the same repository produces a deterministically named
  output. If the file already exists, the command aborts with exit code
  4 unless `--force` is passed (which moves the existing file to
  `<output>.bak` before writing).
- **Interruptibility**: cancelling the task mid-session (via `ah task
cancel` or the equivalent TUI / web action) terminates the agent
  cleanly. Any work in progress remains in the working tree as the
  agent left it.
- **Cost reporting**: at session end, the standard task-status surfaces
  report the agent's token usage if the provider supports it. The
  number of internal review cycles the agent ran is whatever the agent
  reports in its final summary.

## See also

- `ah-lib/guides/Iterative-Planning-Pattern.md` — design rationale for
  the pattern this command implements
- `ah-lib/workflows/iterative-planning/` — prompt templates
- `ah-lib/specs/Milestones-Files.md` — the format the output conforms to
- `specs/Workflows.md` — workflow command mechanics
- `specs/REST-Service/API.md` — task dispatch and sub-session
  endpoints
- `specs/Long-Horizon-Task-Execution.md` — the consumer of the
  milestone files this command produces
