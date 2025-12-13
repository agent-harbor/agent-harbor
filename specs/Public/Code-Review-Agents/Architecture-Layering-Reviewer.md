---
title: Architecture & Layering Reviewer
status: Draft
last_updated: 2025-12-13
blocking: warn
---

# Architecture & Layering Reviewer

Reviews code changes for architectural violations, dependency cycles, and module boundary issues. This is a **warning-level** review stream that can escalate to blocking for severe architectural regressions.

## Rationale

Maintaining clean architecture requires constant vigilance. Small violations accumulate into unmaintainable systems. This reviewer catches layering violations early, before they become entrenched.

## Prompt

```
TOPIC: ARCHITECTURE / LAYERING / MODULE BOUNDARIES

Validate that the diff improves or preserves architecture.

CHECKLIST - Flag:

1. LAYERING VIOLATIONS
   - UI/presentation layer importing storage/database directly
   - High-level modules depending on low-level implementation details
   - Business logic importing transport/protocol specifics
   - Wrong dependency direction (should depend on abstractions)

2. CYCLIC DEPENDENCIES
   - Direct cycles: A imports B, B imports A
   - Transitive cycles: A → B → C → A
   - Type-level cycles (even if runtime is fine)

3. CROSS-PLATFORM DESIGN REGRESSIONS
   - Platform-specific code leaking into shared core
   - #[cfg] blocks growing in shared modules
   - Platform abstractions being bypassed

4. MODULE RESPONSIBILITY ISSUES
   - "Misc" or "utils" modules growing unboundedly
   - Single module doing too many things
   - Related functionality split across unrelated modules
   - Public API surface larger than necessary

EXPECTED LAYERING (typical project):
```

┌─────────────────────────────────┐
│ UI / CLI / API │ ← Can import: domain, infra adapters
├─────────────────────────────────┤
│ Domain / Core │ ← Can import: nothing external
├─────────────────────────────────┤
│ Infrastructure Adapters │ ← Can import: domain (implements traits)
├─────────────────────────────────┤
│ External (DB, HTTP, FS) │ ← External crates only
└─────────────────────────────────┘

```

OUTPUT RULES:

- Only request refactors if the change will:
  - Create recurring friction
  - Block future work
  - Make testing significantly harder

- When failing, propose:
  - Concrete alternative module split
  - Correct dependency direction
  - Migration path if refactor is large

- For "utils" creep: suggest specific module names based on responsibility
```

## Example Output

````markdown
## Verdict

`warn`

## Warnings (warn)

- [SEVERITY: medium] **src/api/handlers/users.rs:12** - Layering violation
  - Evidence: Direct import of database module:
    ```rust
    use crate::db::postgres::UserRepository;
    ```
  - Issue: API layer should depend on domain trait, not concrete implementation
  - Suggestion: Import the trait instead:
    ```rust
    use crate::domain::repositories::UserRepository;
    ```
    Inject the concrete implementation at startup.

- [SEVERITY: medium] **crates/core/src/lib.rs** - Platform code in shared core
  - Evidence: Added `#[cfg(target_os = "linux")]` block with 45 lines
  - Issue: Core crate should be platform-agnostic
  - Suggestion: Move to `crates/platform-linux/` and expose via trait

## Suggestions (non-blocking)

- **src/utils/mod.rs** - Utils module growing (now 12 submodules)
  - Evidence: Added `string_helpers.rs` and `path_helpers.rs`
  - Rationale: Consider splitting into purpose-specific crates:
    - `crates/ah-strings/` for string utilities
    - `crates/ah-paths/` for path manipulation
  - Note: Not blocking, but worth addressing before it grows further

## Questions / Required Follow-ups

- Question about **src/domain/user.rs:89**: This imports `reqwest::Client`. Is HTTP fetching part of domain logic, or should this be an injected service?
````

## Configuration

```toml
[code_review.architecture]
enabled = true
blocking = false  # Escalates to blocking for cycles
model = "haiku"
timeout = "5m"

# Define expected layer structure
[code_review.architecture.layers]
presentation = ["src/api/", "src/cli/", "src/tui/"]
domain = ["src/domain/", "crates/ah-domain-types/"]
infrastructure = ["src/infra/", "src/adapters/"]

# Forbidden imports (from → to)
[code_review.architecture.forbidden]
"src/domain/" = ["src/api/", "src/infra/", "reqwest", "sqlx"]
"crates/ah-domain-types/" = ["tokio", "axum"]
```
