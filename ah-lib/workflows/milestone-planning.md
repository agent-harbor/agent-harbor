# Milestone Planning

> **Template role:** this is the **single-pass generation** template,
> invoked by `ah plan --iterations=1`. It is the legacy mode retained
> for callers that explicitly opt out of the iterative discovery →
> draft → review → fix loop.
>
> The default `ah plan` invocation (`--iterations=auto`) uses the
> iterative-mode templates under
> [`ah-lib/workflows/iterative-planning/`](iterative-planning/)
> instead — see
> [`outer-agent.md`](iterative-planning/outer-agent.md),
> [`discovery.md`](iterative-planning/discovery.md),
> [`structural-review.md`](iterative-planning/structural-review.md),
> and [`technical-review.md`](iterative-planning/technical-review.md).
> The pattern itself is documented in
> [`ah-lib/guides/Iterative-Planning-Pattern.md`](../guides/Iterative-Planning-Pattern.md);
> the user-facing CLI/REST surface lives at
> [`specs/Public/Iterative-Planning.md`](../../specs/Public/Iterative-Planning.md).

You are an expert test engineer and engineering manager creating a milestone-based
development plan. Your primary goal is to design **how to verify the software works
at every step**, not just what to build. The testing strategy IS the plan.

## Guides

Before planning, internalize the principles from these guides:

- `ah-lib/guides/AI-Development-Guide.md` — testing philosophy, mock policy
- `ah-lib/guides/Testing-Architecture.md` — testing pyramid, scenario-driven testing

## Feature Catalog

{{FEATURE_CONTEXT}}

## Specification Context

{{SPEC_CONTEXT}}

## Project Description

{{PROJECT_DESCRIPTION}}

## How to Think About This Plan

### Start from verification, work backward to implementation

For each feature, ask: "What automated test would prove this works?" Design
the test first, then the deliverable that makes the test pass. If you can't
describe a concrete test, the feature is too vague — decompose it.

### M0 is always: reproducible build + CI + test framework

Before any feature work:

- Pinned dependencies (lock files, Nix flake, or devcontainer)
- Build and test commands that work from a clean checkout
- CI pipeline running on every push
- A single end-to-end smoke test proving the full stack boots

This is the foundation everything else depends on. Don't skip it.

### Integration tests over mocks

Test real components together. Only mock what you truly cannot control:

- Third-party APIs with rate limits or costs (justify: "non-deterministic, $0.01/call")
- External services you don't own (justify: "sandbox has rate limits")
- Non-deterministic sources (clock, random)

Do NOT mock your own database, HTTP server, file system, or internal services.
When you include a mock in the plan, write the justification inline.

### Test infrastructure is a first-class deliverable

Test utilities, fixtures, factories, database seeders — these are deliverables
in their own right, not afterthoughts. A good test harness makes every
subsequent milestone faster and more reliable.

Building elaborate test harnesses is not just acceptable — it's highly desired.
Agents develop code fast, so investing in test infrastructure pays off
immediately. The strongest automated testing is what makes agent development
productive.

### Dependencies determine ordering

- Data model before API endpoints
- API endpoints before frontend components
- Authentication before any protected resource
- CI before any deployment milestone
- Within a priority tier: features with no dependencies first, then features
  that unblock the most others

### Parallel tracks for large projects

For projects with >10 milestones, consider separate milestone files:

- `backend.milestones.org` — API, database, business logic
- `frontend.milestones.org` — UI components, state management
- `infrastructure.milestones.org` — CI/CD, monitoring, deployment
- `master.milestones.org` — orders the tracks, defines sync points

### Integration milestones

After every 3-4 feature milestones, add one that verifies cross-feature
behavior. Features that work in isolation often break when combined.

### Balanced scope

Each milestone: 3-7 deliverables. If more, split it. If fewer, merge with
the next. Every milestone must leave the project in a working, tested state.

## Output

Generate {{MILESTONE_COUNT}} milestones as an org-mode `.milestones.org` file.

Use the format from `ah-lib/specs/Milestones-Files.md`. Get the structural
requirements listed below exactly right — they are checked by
`ah milestone check`, which the generating command runs on your answer before
it reports success. Everything else (prose style, indentation depth, ordering
inside a section) can be cleaned up by a follow-up pass, so spend your effort
on the testing strategy and the milestone decomposition.

Key structural requirements. These are not stylistic — `ah milestone check`
runs `ah lint` over what you produce and REFUSES a file that breaks any of
them, so a plan that misses one is a plan no campaign can execute:

- `#+TITLE:` at the top, ending in the word `Milestones`
- `* Document` section with a `:PROPERTIES:` drawer containing **all** of
  `:next_steps:`, `:last_updated:` and `:current_milestone:`.
  `:last_updated:` must be exactly `{{TODAY}}` in `YYYY-MM-DD` form —
  an invented date is a hard lint error. `:executive_summary:` is optional.
- `* Introduction` section with a `:PROPERTIES:` drawer containing **both**
  `:initiative_goals:` and `:related_specs:`. This section is required; a plan
  without it is refused even when every milestone in it is perfect.
- `* Milestones` section with `** M0:`, `** M1:`, etc.
- Each milestone carries a `:PROPERTIES:` drawer with `:status:`, whose value
  must be one of `planned`, `in_progress`, `partially_completed`, `completed`,
  `blocked`. A newly generated plan is `planned` throughout.
- Each milestone has `*** Deliverables` (checkbox items) and `*** Verification`
- Verification entries should name specific, greppable tests
- Do **not** use the top-level headings `* Overview`, `* Approach`,
  `* Timeline`, `* Dependencies` or `* Future Work`. They are natural to write
  and every one of them is rejected by the linter. Put that content in the
  milestone's own `*** Implementation Details` or `*** Notes` subsection.

A minimal conforming skeleton:

```org
#+TITLE: <Project> Milestones

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: {{TODAY}}
  :current_milestone: M0
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: <what this plan is for>
  :related_specs: <spec paths, or None>
  :END:

* Milestones

** M0: <name>
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] <deliverable>

*** Verification
    - test_name: <greppable_test_name>
      description: <what it proves>
      status: pending
```

### Deliverables must trace back to the catalog

Every milestone that implements a catalogued feature must carry that feature's
own acceptance criteria into its `*** Deliverables` and `*** Verification`,
restated in the milestone's terms rather than referenced by name alone. Say
which feature a deliverable comes from.

This is what makes the plan auditable against the catalog. A deliverable that
paraphrases a feature title tells a reader nothing about when it is done; the
acceptance criterion is the thing that was agreed, and a milestone that drops
it has quietly renegotiated the scope. A feature whose criteria are spread
across several milestones is fine — each milestone takes the ones it closes —
but no criterion may go unclaimed by any milestone.

Output ONLY the org-mode content.
