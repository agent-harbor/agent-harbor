# Iterative Planning Workflow Templates

This directory contains the four prompt templates that back the `ah plan`
command. They are loaded by the iterative-planning execution driver and
filled with placeholders at session start.

## Files

| File | Role | Dispatched by |
| --- | --- | --- |
| `outer-agent.md` | The orchestrator that runs the planning session: discovery, draft, review loop, fix loop, final review, report | The REST iterative-planning driver |
| `discovery.md` | Sub-agent that produces a structured inventory of artifacts relevant to the planning goal | The outer agent, once per session (occasionally twice) |
| `structural-review.md` | Sub-agent that reviews the milestone file for conformance to the format specification | The outer agent, once per review iteration |
| `technical-review.md` | Sub-agent that reviews the milestone file for factual accuracy against the codebase | The outer agent, once per review iteration |

Structural and technical reviewers run in parallel within an iteration.

## Placeholders

Each template uses Jinja2-style `{{PLACEHOLDER}}` substitution. The
iterative-planning driver fills them at session start from the request's
`taskExecutor.iterativePlanning` object (see
`specs/Public/Iterative-Planning.md`).

Common placeholders shared across templates:

- `{{GOAL}}` — the user's free-form goal
- `{{OUTPUT_PATH}}` — the milestone file's path
- `{{REPO_ROOT}}` — repository root the planner operates against
- `{{MILESTONES_SPEC_PATH}}` — path to the milestone-file format spec
- `{{RELATED_SPECS}}` — pre-identified relevant specs

Outer-agent-only placeholders:

- `{{ITERATION_MODE}}` — `1` | `auto` | `<N>`
- `{{MAX_ITERATIONS}}` — safety cap for `auto`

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
