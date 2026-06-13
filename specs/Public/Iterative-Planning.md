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

| Flag                        | Default            | Description                                                                                                                                                                                                   |
| --------------------------- | ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--iterations {1\|auto\|N}` | `auto`             | Iteration policy. `1` = draft only, no review. `auto` = the agent reviews and refines until it judges the milestone file clean. `N` = exactly N review-and-fix cycles followed by one final review-only pass. |
| `--output PATH`             | inferred           | Where to write the milestone file. See "Output path" below.                                                                                                                                                   |
| `--directory DIR`           | `specs/Public`     | When `--output` is not given, the directory the inferred path falls under.                                                                                                                                    |
| `--related-spec PATH`       | none, repeatable   | Spec file(s) the planner should treat as pre-identified relevant context. The discovery phase still runs, but these are reported as already in-scope.                                                         |
| `--from-spec PATH`          | none               | Treat the given specification document as the primary planning source. The planner derives the milestone file from this document plus its discovery findings.                                                 |
| `--service NAME`            | configured default | Which LLM provider runs the planning agent. See `ah-cli/src/provider_discovery.rs`.                                                                                                                           |
| `--no-final-review`         | off                | In `auto` and `<N>` modes, skip the final review-only pass. Reduces token cost; loses the safety net for the last fix batch.                                                                                  |
| `--dry-run`                 | off                | Parse flags, infer the output path, and exit without launching the agent. Useful for verifying the inferred path.                                                                                             |

The `--iterations` flag accepts:

- The literal string `1` — equivalent to "draft only, no review"
- The literal string `auto` — the agent decides when to stop
- Any positive integer — exactly N review-and-fix cycles plus one final
  review-only pass

The string `0` is rejected. There is no separate cap flag; under `auto`
the agent decides when further review won't help.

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
   - `ITERATIONS` ← the `iterations` workflow-command option,
     defaulting to `auto`
   - `MILESTONES_SPEC_PATH` ← `ah-lib/specs/Milestones-Files.md`

The substituted text becomes the `prompt` field of the resulting task,
which the agent reads and acts on. No special REST mode is involved; the
planning workflow is entirely encoded in the prompt.

Workflow-command options follow the syntax in
`specs/Public/Workflows.md`. Supported options:

```
/plan iterations=auto output=specs/Public/X.milestones.org
Goal text here.
```

The full option set mirrors the CLI flags above.

## Loop Driver dispatch

The iterative-planning feature is a _prompt generator_ driving a single
agent invocation; the standard task-launch path applies, no special
mode is required.

`ah plan` builds a `POST /api/v1/tasks` request per
`specs/Public/REST-Service/API.md` with:

- `prompt`: the substituted outer-agent prompt (the agent reads this
  and follows the embedded Phase A–F instructions itself, using its
  built-in tools)
- `taskExecutor.engine`: `"agent-harbor"`

The agent orchestrates Discovery → Draft → Review → Fix → FinalReview →
Report itself, using its built-in Read/Edit/Write/Bash/Task tools. It
decides when to stop iterating per the policy embedded in the prompt
(based on the `--iterations` value). No external loop driver, no REST
sub-session routing, no dispatcher.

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

- `0` — agent ran to completion and produced the milestone file
- `1` — goal-input error (empty prompt, malformed flags, conflicting
  output paths)
- `3` — agent dispatch failure (LLM provider unreachable, daemon
  rejected the task request)
- `4` — output-path conflict the user did not resolve (a file exists
  at the target path and `--force` was not given)

Anything outside the happy path (the agent aborts mid-session, the
produced milestone is incomplete, the lint pass fails) is the user's
to inspect via the usual task-status surfaces.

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
- `specs/Public/Workflows.md` — workflow command mechanics
- `specs/Public/REST-Service/API.md` — task dispatch and sub-session
  endpoints
- `specs/Public/Long-Horizon-Task-Execution.md` — the consumer of the
  milestone files this command produces
