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

```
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

OUTPUT RULES:

- Do NOT nitpick formatting if automated formatting exists (rustfmt, prettier, etc.)
- Focus on idioms that affect:
  - Clarity for future readers
  - Safety (e.g., iterator vs manual loop in Rust)
  - Future changes (e.g., tight coupling that will bite later)

- Provide "before/after" snippets for recommended idiomatic refactors

- Mark severity based on impact:
  - HIGH: Pattern will cause bugs or major confusion
  - MEDIUM: Pattern diverges from project norms, hurts consistency
  - LOW: Could be more idiomatic, minor improvement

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
```

## Example Output

````markdown
## Verdict

`warn`

## Warnings (warn)

- [SEVERITY: medium] **src/parser/mod.rs:45-52** - Manual loop instead of iterator
  - Evidence:
    ```rust
    let mut results = Vec::new();
    for item in items {
        if item.is_valid() {
            results.push(item.transform());
        }
    }
    ```
  - Suggestion: Use iterator chain for clarity:
    ```rust
    let results: Vec<_> = items
        .iter()
        .filter(|item| item.is_valid())
        .map(|item| item.transform())
        .collect();
    ```

## Suggestions (non-blocking)

- **src/api/handlers.rs:23** - Consider using `?` operator
  - Evidence: `match result { Ok(v) => v, Err(e) => return Err(e) }`
  - Rationale: `result?` is the idiomatic Rust pattern

- **src/config/mod.rs:78** - Project convention uses `snake_case` for config keys
  - Evidence: `apiKey` should be `api_key` per project conventions
  - Rationale: Consistency with other config files
````

## Configuration

```toml
[code_review.idioms]
enabled = true
blocking = false
model = "haiku"
timeout = "5m"

# Path to project conventions document (optional)
conventions_file = "CONTRIBUTING.md"

# Languages to apply ecosystem idiom checks
languages = ["rust", "typescript", "python"]
```
