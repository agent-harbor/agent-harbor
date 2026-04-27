# Milestone Plan Feasibility Review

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
