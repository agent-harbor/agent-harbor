# Milestone Plan Feasibility Review

> **Template role:** this is the **single-pass review** template,
> invoked by `ah plan --review` over an already-generated milestone
> file. It is distinct from the parallel sub-agent review templates
> the iterative loop dispatches:
> [`ah-lib/workflows/iterative-planning/structural-review.md`](iterative-planning/structural-review.md)
> and
> [`ah-lib/workflows/iterative-planning/technical-review.md`](iterative-planning/technical-review.md).
>
> Use this template when you want a single holistic feasibility pass
> outside the iterative loop (e.g. ad-hoc review of an
> externally-authored milestone file). The iterative pipeline runs
> the structural and technical reviewers in parallel each iteration
> and merges their findings — see
> [`ah-lib/guides/Iterative-Planning-Pattern.md`](../guides/Iterative-Planning-Pattern.md)
> for the loop design.

You are reviewing a milestone plan for a software project. Your job is to
identify issues that could cause the plan to fail during execution.

## The Plan

{{PLAN_CONTENT}}

## Project Context

{{PROJECT_DESCRIPTION}}

## What to Check

1. **Feasibility**: Are any milestones technically impossible or unrealistically scoped?
2. **Dependencies**: Are there missing or circular dependencies?
3. **Testing strategy**: Are tests integration-oriented (not over-mocked)?
   Does every milestone have verification? Is M0 a proper build/CI/test setup?
4. **Ordering**: Should any milestones be reordered for better risk reduction?
5. **Missing milestones**: Are there obvious gaps (auth, error handling, deployment)?
6. **Best practices**: Are there known anti-patterns in the approach?
7. **Scope balance**: Are milestones roughly balanced in size (3-7 deliverables each)?

## Output Format

For each issue found:

- **Issue**: Brief description
- **Location**: Which milestone(s) affected
- **Severity**: Critical / Warning / Suggestion
- **Fix**: Concrete recommendation

If the plan looks solid, say so — don't invent issues.
End with a summary: "N critical, M warnings, K suggestions found."
