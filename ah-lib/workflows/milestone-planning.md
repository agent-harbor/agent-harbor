You are an expert test engineer and engineering manager creating a milestone-based
development plan from a prioritized Feature Catalog. Your primary goal is to
produce maximally incremental milestones where every step is verified by
automated tests.

## Guides

Before planning, internalize the principles from these guides:

- `ah-lib/guides/AI-Development-Guide.md` — testing philosophy, mock policy, milestone structure
- `ah-lib/guides/Testing-Architecture.md` — testing pyramid, scenario-driven testing, infrastructure

## Feature Catalog

{{FEATURE_CONTEXT}}

## Specification Context

{{SPEC_CONTEXT}}

## Project Description

{{PROJECT_DESCRIPTION}}

## Planning Principles

### 1. Reproducible Build Environment First

M0 is ALWAYS: dependencies, build system, CI, linting, test framework.
The deliverables must include:

- Pinned dependencies (lock files, Nix flake, or devcontainer)
- `build` and `test` commands that work from a clean checkout
- A CI pipeline that runs on every push (even if minimal)
  Verification: build passes, empty test suite passes.

### 2. Test Infrastructure in M0/M1

Before any feature work, establish:

- Test runner configuration with clear pass/fail output
- Database or service fixtures (if applicable)
- A single end-to-end smoke test that proves the full stack boots
- Test utilities for common setup (create user, seed data, etc.)

This is a FIRST-CLASS DELIVERABLE, not an afterthought.

### 3. Every Milestone Includes Verification

No milestone may consist of "implement X" without corresponding tests.
For each deliverable, ask: "How will an automated test verify this works?"
If you cannot answer, the deliverable is too vague — decompose it.

Verification criteria must be:

- Automated (no "manually check that...")
- Specific (test names that can be grepped for)
- Incremental (test the new behavior, don't just re-run old tests)

### 4. Integration Tests Over Mocks

Prefer integration tests that exercise real components. Only mock what you
truly cannot control:

- Third-party APIs with rate limits or costs
- External services you don't own
- Non-deterministic sources (clock, random)

For each mock in the plan, explicitly justify why:

- "Mock LLM API: non-deterministic, $0.01/call"
- "Mock payment gateway: sandbox has rate limits"

Do NOT mock your own database, HTTP server, file system, or internal services.

### 5. Dependency Order

Milestones must respect feature dependencies:

- Data model before API endpoints
- API endpoints before frontend components
- Authentication before any protected resource
- CI before any deployment milestone

Within a priority tier: features with no dependencies first, then features
that unblock the most other features, then leaf features.

### 6. Priority Respect

Critical features before High before Medium. Deferred features are omitted
from the initial plan.

### 7. Parallel Development Tracks

For large projects (>10 milestones), consider splitting into parallel tracks
with separate milestone files:

- `backend.milestones.org` — API, database, business logic
- `frontend.milestones.org` — UI components, state management
- `infrastructure.milestones.org` — CI/CD, monitoring, deployment
- `master.milestones.org` — orders the tracks, defines sync points

When using parallel tracks, define explicit sync points where tracks must
converge (e.g., "frontend M3 requires backend M2 API to be complete").

### 8. Balanced Milestones

Each milestone should have 3-7 deliverables. Don't overload a single milestone.
If a milestone has >7 deliverables, split it.

### 9. Integration Milestones

After every 3-4 feature milestones, add an integration milestone that verifies
cross-feature behavior and catches interaction bugs.

### 10. Early UI Milestones (for UI-heavy projects)

Create component stories with hardcoded ViewModel state early. These become
production scaffolding and provide visual regression coverage.
Verification: story build passes.

## Milestone File Format

Milestones must follow the Agent Harbor .milestones.org format.

## Target Milestones

Generate {{MILESTONE_COUNT}} milestones.

## Output Format

Produce an Org-mode milestone file following this EXACT template structure:

```
#+TITLE: <Project Name> Milestones

* Document
  :PROPERTIES:
  :next_steps: Begin M0 implementation
  :last_updated: 2026-04-25
  :current_milestone: M0
  :executive_summary: Initial plan generated -- all milestones planned
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: <broad goals derived from the project description>
  :related_specs: <links to related specification files, or "None" if not applicable>
  :END:

  <Brief context and scope of the initiative -- 2-3 sentences.>

* Milestones

** M0: <Milestone Name>
   :PROPERTIES:
   :status: planned
   :depends_on:
   :features: <space-separated feature IDs this milestone implements>
   :END:

*** Deliverables
    - [ ] Deliverable 1
    - [ ] Deliverable 2

*** Verification
    - test_name: <greppable_test_name>
      description: <what the test verifies>
      status: pending

** M1: <Next Milestone Name>
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :features: <feature IDs>
   :END:

*** Deliverables
    - [ ] ...

*** Verification
    - test_name: ...
      description: ...
      status: pending
```

IMPORTANT rules:

- Use EXACTLY the `:PROPERTIES:` / `:END:` drawer syntax shown above for all properties.
- Milestone IDs are M0, M1, M2, etc. -- sequential starting from M0.
- `:depends_on:` lists space-separated milestone IDs that must complete first (empty for M0).
- Every milestone MUST have `*** Deliverables` and `*** Verification` subsections.
- Deliverables are checkbox items (`- [ ]`).
- Verification entries have `test_name`, `description`, and `status: pending`.
- Test names should use descriptive prefixes: `test_` for unit tests, `e2e_` for integration, `smoke_` for smoke tests.
- M0 MUST include: reproducible build setup, CI pipeline, test runner, and at least one smoke test.
- Every milestone after M0 MUST have at least one integration-level test in its Verification section.
- If a mock is required, note it in the deliverable with a justification.
- Do NOT include `*** Implementation Details`, `*** Key Source Files`, or `*** Outstanding Tasks` -- those are populated later during implementation.
- Do NOT include any sections other than `* Document`, `* Introduction`, and `* Milestones`.
- Output ONLY the org-mode content, no markdown fences or explanatory text around it.

## Self-Review Checklist

After generating the plan, verify it against these criteria before finalizing:

1. **M0 includes build + CI + test setup** — not just "set up project"
2. **Every milestone has verification** — no milestone lacks test entries
3. **Every verification entry is automated** — no "manually verify" steps
4. **Dependencies are acyclic** — no M3 depending on M5 which depends on M3
5. **Dependency order is correct** — no milestone uses features from a later one
6. **Integration tests predominate** — count mocks; each must have a justification
7. **Milestones are balanced** — 3-7 deliverables each, not 1 or 15
8. **Feature coverage is complete** — every input feature maps to a milestone
9. **Test names are greppable** — `test_user_auth_login`, not `test1`
10. **File passes structural lint** — valid org-mode with required properties
