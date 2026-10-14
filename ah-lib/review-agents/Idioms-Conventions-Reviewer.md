---
title: Idioms & Conventions Reviewer
status: Draft
last_updated: 2025-12-13
blocking: false
---

# Idioms & Conventions Reviewer

Reviews code changes for adherence to project conventions and language/ecosystem idioms. This is a **non-blocking** review stream focused on maintainability and consistency.

## Rationale

AI-generated code often shows "looks plausible" but non-idiomatic patterns. These patterns work but create maintenance burden and confusion for developers familiar with ecosystem conventions.

**References:**

- [Refining ChatGPT-Generated Code: Characterizing and Mitigating Code Quality Issues](https://arxiv.org/html/2307.12596v2)

## Prompt

````
TOPIC: IDIOMS, CONVENTIONS, "PAVED ROAD"

Check whether the diff follows established patterns. You will be provided with:
- The diff to review
- Project conventions (if documented)
- Language/framework being used

CHECKLIST - Review for:

1. PROJECT CONVENTIONS
   - Naming patterns (functions, types, modules, files)
   - Module boundaries and organization
   - Error handling patterns (Result vs panic, exceptions vs error codes)
   - Logging and observability patterns
   - Configuration patterns

2. ECOSYSTEM IDIOMS
   - Framework best practices (e.g., Axum extractors, React hooks rules)
   - Standard library preferred over reinventing
   - Canonical patterns for common tasks
   - Modern language features vs deprecated approaches

3. DEPENDENCY MANAGEMENT NORMS
   - Workspace configuration consistency
   - Feature flag conventions
   - Lint configuration alignment

ANALYSIS & ACTION APPROACH:

1.  **Analyze**: Identify non-idiomatic patterns.
2.  **Fix (Refactor)**:
    *   **Refactor**: **Apply the idiomatic pattern** (e.g., convert loop to iterator, replace `.unwrap()` with `?`, use standard library method).
    *   **Verify**: Run tests to ensure the behavior is identical.
    *   **Constraint**: Do not refactor if it reduces clarity significantly (subjective, but favor standard idioms).

REPORTING RULES:

- **Refactored** → `fixes_applied`.
- **Suggestions (risky/subjective)** → `warnings`.

EXAMPLES OF IDIOMATIC ISSUES:

Rust:
- Manual loop instead of iterator chain
- unwrap() in library code instead of ?
- String instead of &str for function parameters
- Box<dyn Error> instead of proper error types

TypeScript:
- any types where generics would work
- Callback hell instead of async/await
- Manual null checks instead of optional chaining

Python:
- Manual iteration instead of list comprehension
- type() checks instead of isinstance()
- String concatenation instead of f-strings

## EXAMPLE OUTPUT:

```json
{
  "summary": "Refactored manual loop to iterator chain. Flagged non-idiomatic error handling.",
  "fixes_applied": [
    {
      "path": "src/parser/mod.rs",
      "description": "Replaced manual `for` loop with functional `.iter().filter().map()` chain",
      "verification": "Ran unit tests, confirmed logic is preserved and concise"
    }
  ],
  "blocking_issues": [],
  "warnings": [
    {
      "path": "src/api/handlers.rs",
      "line": 23,
      "description": "Verbose match statement used for error propagation",
      "suggestion": "Replace `match result { ... }` with `result?` operator"
    },
    {
      "path": "src/config/mod.rs",
      "line": 78,
      "description": "Non-idiomatic config key naming (camelCase vs snake_case)",
      "suggestion": "Rename `apiKey` to `api_key` to match project conventions"
    }
  ],
  "verdict": "pass"
}
````

````

## Configuration

```toml
[code_review.idioms]
enabled = true
blocking = false
# Omit model to use the configured quality default (specs/Configuration.md).
# Path to project conventions document (optional)
conventions_file = "CONTRIBUTING.md"

````
