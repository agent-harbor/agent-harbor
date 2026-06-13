# Iterative Planning Workflow Templates

This directory contains the four prompt templates that back the `ah plan`
command. Architecturally `ah plan` is a _prompt generator_: the
`outer-agent.md` template is substituted with placeholders and shipped
as the prompt for a single agent invocation. That agent reads the
embedded Phase A–F instructions and runs the workflow itself using its
built-in tools (Read, Edit, Write, Bash, Task), dispatching review
sub-tasks via the `Task` tool against the sub-agent templates below.

## Files

| File                   | Role                                                                                                                                                |
| ---------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `outer-agent.md`       | The orchestrator that runs the planning session: discovery, draft, review loop, fix loop, final review, report. Substituted into the task's prompt. |
| `discovery.md`         | Sub-agent that produces a structured inventory of artifacts relevant to the planning goal. Referenced by path from the outer-agent prompt.          |
| `structural-review.md` | Sub-agent that reviews the milestone file for conformance to the format specification. Referenced by path from the outer-agent prompt.              |
| `technical-review.md`  | Sub-agent that reviews the milestone file for factual accuracy against the codebase. Referenced by path from the outer-agent prompt.                |

The outer agent runs the structural and technical reviewers in
parallel within an iteration via its `Task` tool.

## Placeholders

Each template uses Jinja2-style `{{PLACEHOLDER}}` substitution. The
shared `crates/ah-workflows/src/plan_resolver.rs` helper fills the
outer-agent placeholders from the CLI / TUI / WebUI inputs at session
start; the agent itself fills the sub-agent placeholders when it
dispatches reviewers via `Task`.

Common placeholders shared across templates:

- `{{GOAL}}` — the user's free-form goal
- `{{OUTPUT_PATH}}` — the milestone file's path
- `{{REPO_ROOT}}` — repository root the planner operates against
- `{{MILESTONES_SPEC_PATH}}` — path to the milestone-file format spec
- `{{RELATED_SPECS}}` — pre-identified relevant specs

Outer-agent-only placeholders:

- `{{ITERATIONS}}` — `1` | `auto` | `<N>`

Reviewer-only placeholders:

- `{{MILESTONE_FILE_PATH}}` — the file under review
- `{{DISCOVERY_INVENTORY_PATH}}` — the discovery report (technical
  reviewer only)
- `{{ITERATION_NUMBER}}` — which review pass this is
- `{{ADDRESSED_FINDINGS}}` — findings previous iterations resolved
  (technical reviewer only)
- `{{ACCEPTABLE_CONVENTIONS}}` — codebase-wide patterns the strict
  format spec does not explicitly mention but that prior planning files
  use (structural reviewer only)

## Why this directory exists

The pattern these templates implement is documented in
`ah-lib/guides/Iterative-Planning-Pattern.md`. The user-facing CLI surface
is documented in `specs/Public/Iterative-Planning.md`. This README only
inventories the files; the design rationale lives in the guide.

## Versioning

When changing a template, prefer adding to it over removing from it.
Reviewers and the outer agent are calibrated to the current shape; a
fundamental restructure should be paired with a corresponding update to
the design guide so the contract stays explicit.

If a template change is incompatible with prior milestone files
(e.g. a new mandatory field), document the breaking change in the
guide's "See also" section and bump the in-band version comment at the
top of the template.
