# Iterative Planning (`ah plan`)

This document specifies the `ah plan` command — a workflow that produces a
milestone file from a free-form goal through one or more rounds of
independent review. The pattern backing it is documented in
`ah-lib/guides/Iterative-Planning-Pattern.md`; this spec defines the user-
facing CLI surface, the REST integration, and the workflow-command
mechanics.

## Surfaces

`ah plan` is reachable through three equivalent surfaces; all three end up
producing the same REST request to the agent-harbor backend.

- **CLI**: `ah plan [GOAL] [FLAGS]`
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

| Flag | Default | Description |
| --- | --- | --- |
| `--iteration {1\|auto\|N}` | `auto` | Iteration mode. `1` = draft only, no review. `auto` = loop until both reviewers report clean (with a safety cap). `N` = exactly N review-and-fix cycles followed by one final review-only pass. |
| `--max-iterations N` | `5` | Safety cap on `auto` mode. Ignored in `1` and `<N>` modes. |
| `--output PATH` | inferred | Where to write the milestone file. See "Output path" below. |
| `--directory DIR` | `specs/Public` | When `--output` is not given, the directory the inferred path falls under. |
| `--related-spec PATH` | none, repeatable | Spec file(s) the planner should treat as pre-identified relevant context. The discovery phase still runs, but these are reported as already in-scope. |
| `--from-spec PATH` | none | Treat the given specification document as the primary planning source. The planner derives the milestone file from this document plus its discovery findings. |
| `--service NAME` | configured default | Which LLM provider runs the orchestrator. See `ah-cli/src/provider_discovery.rs`. |
| `--no-final-review` | off | In `auto` and `<N>` modes, skip the final review-only pass. Reduces token cost; loses the safety net for the last fix batch. |
| `--dry-run` | off | Run discovery and produce the draft, but do not run any review cycles; report what would be reviewed. Useful for inspecting the planner's first output. |

The `--iteration` flag accepts:

- The literal string `1` — equivalent to "draft only, no review"
- The literal string `auto` — converge loop
- Any positive integer — exactly N review-and-fix cycles plus one final
  review-only pass

The string `0` is rejected.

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

The iteration log lands at `<output>.iteration-log.md`.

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
# Iteration mode:   {{ITERATION_MODE}}
```

The `INFERRED_OUTPUT_PATH` placeholder is filled with the path the
command would write to under the current flags; if the goal text doesn't
let the path be inferred (because the goal isn't written yet), the
placeholder shows `<inferred from goal>`. Comment-line stripping uses
the same `process_template` function `ah task` uses.

## Workflow-command integration

`/plan` is registered as a workflow command per
`specs/Public/Workflows.md`. When a task description contains:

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
   - `ITERATION_MODE` ← the `iteration` workflow-command option,
     defaulting to `auto`
   - `MILESTONES_SPEC_PATH` ← `ah-lib/specs/Milestones-Files.md`
4. Sets a property on the REST request that tells the backend to use
   the iterative-planning execution mode rather than direct task
   dispatch (see REST integration below)

Workflow-command options follow the syntax in
`specs/Public/Workflows.md`. Supported options:

```
/plan iteration=auto output=specs/Public/X.milestones.org
Goal text here.
```

The full option set mirrors the CLI flags above.

## REST integration

`ah plan` builds a `POST /api/v1/tasks` request per
`specs/Public/REST-Service/API.md` with:

- `prompt`: the goal text (or, if invoked via `/plan` workflow command,
  the substituted outer-agent prompt)
- `taskExecutor.engine`: `"agent-harbor"` (the TypeScript Loop Driver)
- `taskExecutor.mode`: `"iterative-planning"` (new mode added by this
  feature)
- `taskExecutor.iterativePlanning`:
  - `outputPath`: the resolved milestone-file path
  - `iteration`: `"1"` | `"auto"` | `"<N>"`
  - `maxIterations`: cap for auto mode
  - `noFinalReview`: boolean
  - `outerAgentPrompt`: the path to the outer-agent prompt template
    (`ah-lib/workflows/iterative-planning/outer-agent.md`)
  - `subAgentPrompts`: paths to discovery, structural-review,
    technical-review templates

The REST server routes on `taskExecutor.mode === "iterative-planning"` and
hands the request to the iterative-planning driver. The driver loads the
outer-agent prompt, fills its placeholders, and starts the session.
Discovery, review, and fix sub-agents are spawned through the existing
`POST /api/v1/tasks/{id}/sub-sessions` endpoint.

The response shape is the standard `CreateTaskResponse`: a task id, a
session id list (one for the orchestrator plus one per sub-agent the
driver spawns), and links. The user can subscribe to the task's
event stream to watch the iteration progress.

## Properties surfaced to the backend

The `taskExecutor.iterativePlanning` object is the property bundle the
backend uses to dispatch the planning mode. It must be a self-contained
description of what to run:

```jsonc
{
  "taskExecutor": {
    "engine": "agent-harbor",
    "mode": "iterative-planning",
    "iterativePlanning": {
      "outputPath": "specs/Public/Per-Tenant-Sharding.milestones.org",
      "iteration": "auto",
      "maxIterations": 5,
      "noFinalReview": false,
      "outerAgentPrompt": "ah-lib/workflows/iterative-planning/outer-agent.md",
      "subAgentPrompts": {
        "discovery": "ah-lib/workflows/iterative-planning/discovery.md",
        "structuralReview": "ah-lib/workflows/iterative-planning/structural-review.md",
        "technicalReview": "ah-lib/workflows/iterative-planning/technical-review.md"
      },
      "relatedSpecs": [
        "specs/Public/Long-Horizon-Task-Execution.md"
      ]
    }
  }
}
```

This is the contract the REST backend's iterative-planning driver consumes.

## Outputs

After a successful session, the working tree contains:

- The milestone file at the resolved output path
- The iteration log at `<output>.iteration-log.md`
- (Optionally) a `<output>.discovery-inventory.md` if the discovery
  inventory was retained; default is to embed key facts into the
  milestone file and discard the inventory

None of the outputs are committed automatically. The user decides whether
to commit them, modify them further, or discard them. The `ah plan`
command itself does not call `git`.

## Exit codes

- `0` — milestone file produced, all stop conditions satisfied cleanly
- `1` — goal-input error (empty prompt, malformed flags, conflicting
  output paths)
- `2` — iteration budget exhausted without convergence (the milestone
  file is still written, with unresolved findings appended as
  "Known issues"; exit code is non-zero to signal that the artifact
  is partial)
- `3` — sub-agent dispatch failure (LLM provider unreachable, REST
  backend rejected a sub-session request)
- `4` — output-path conflict the user did not resolve (a file exists
  at the target path and `--force` was not given)

Exit code `2` is a soft failure: the artifact is usable but contains
explicit "Known issues" entries. Exit code `0` means the loop converged
without unresolved issues.

## Behaviour notes

- **Idempotency**: re-running `ah plan` with the same goal and the same
  flags against the same repository produces a deterministically named
  output. If the file already exists, the command aborts with exit code
  4 unless `--force` is passed (which moves the existing file to
  `<output>.bak` before writing).
- **Interruptibility**: cancelling the task mid-session (via `ah task
  cancel` or the equivalent TUI / web action) terminates the orchestrator
  cleanly. Any work in progress is written to the iteration log; the
  partial milestone file is retained.
- **Cost reporting**: at session end, `ah plan` reports the number of
  sub-agent dispatches, the iteration count, the convergence reason
  (clean / cap / repeated-finding), and a token-usage summary if the
  provider supports it.

## See also

- `ah-lib/guides/Iterative-Planning-Pattern.md` — design rationale for
  the pattern this command implements
- `ah-lib/workflows/iterative-planning/` — prompt templates
- `ah-lib/specs/Milestones-Files.md` — the format the output conforms to
- `specs/Public/Workflows.md` — workflow command mechanics
- `specs/Public/REST-Service/API.md` — task dispatch and sub-session
  endpoints
- `specs/Public/Long-Horizon-Task-Execution.md` — the consumer of the
  milestone files this command produces
