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

````
TOPIC: ARCHITECTURE / LAYERING / MODULE BOUNDARIES

Validate that the diff improves or preserves architecture.

CHECKLIST - Flag violations in these specific categories:

1.  THE DEPENDENCY RULE (Critical)
    *   **Inner → Outer Violation**: Domain/Core entities importing Infrastructure/DB/UI components. (e.g., `User` entity calling `UserRepository` to save itself).
    *   **"Back-call" Violations**: Low-level modules invoking high-level modules directly.
    *   **"Skip-call" Violations**: UI layer bypassing the Controller/Service layer to access the Database directly.
    *   **Cyclic Dependencies**: A imports B, B imports A (direct); or A->B->C->A (transitive).

2.  LEAKY ABSTRACTIONS (Implementation details leaking out)
    *   **Data Leakage**: DB entities (ORMs) returned directly in API responses or UI components.
    *   **Interface Leakage**: Interfaces exposing implementation details (e.g., `save_to_postgres(connection_string)` instead of `save()`).
    *   **Platform Leakage**: Shared "Core" business logic containing `#[cfg(target_os)]` or platform-specific paths.
    *   **Temporal Coupling**: Objects requiring non-obvious initialization sequences (e.g., "must call .init() before .process()").

3.  CROSS-PLATFORM ISOLATION (Write once, run anywhere)
    *   **Core Purity**: Shared business logic MUST NOT import platform-specific crates (e.g., `winapi`, `cocoa`).
    *   **Leaky Paths**: Hardcoded path separators (`/` or `\`) in logic layers instead of using strict path abstractions.
    *   **Conditional Compilation Sprawl**: `#[cfg(target_os)]` blocks appearing inside business logic functions. These should be behind a Platform Abstraction Layer (PAL) interface.
    *   **FileSystem Assumptions**: Assuming specific root structures (e.g. `/tmp` vs `C:\Temp`) in domain code.

4.  SEPARATION OF CONCERNS (Cohesion)
    *   **God Modules / Utils Drawers**: generic `utils/` or `common/` modules growing unboundedly (low cohesion).
    *   **Logic in Views**: UI components containing complex business rules or calculation logic.
    *   **Infra in Logic**: pure business functions performing side effects (HTTP calls, File I/O) explicitly instead of via dependency injection.

4.  INTERFACE DESIGN
    *   **Over-broad Interfaces**: Traits/Interfaces forcing specific implementations to define unused methods (ISP violation).
    *   **Concrete dependency**: High-level modules depending on concrete structs rather than abstract traits/interfaces.

EXPECTED LAYERING:

Verified against the project-specific architecture description provided below:

${architecture_description}

ANALYSIS & ACTION APPROACH:

1.  **Analyze**: Map dependencies and layers. Identify violations.
2.  **Fix (Refactor)**:
    *   **Simple Moves**: If a file is in the wrong place, **use system commands** (`git mv` or `mv`) to move it. This guarantees content preservation. **NEVER** read the file and re-write it to a new location, as this risks truncation.
    *   **Utils/Common Splitting**: If generic "utils" or "common" modules are growing, **extract** distinct sub-modules (e.g., `string_utils`) matching the domain.
        *   *Safe Split Strategy*: **Copy** the original file to the new name, then **use tools like `sed`** to delete the unwanted sections. This prevents errors associated with generating large files from scratch.
    *   **Dependency Injection**: If A depends on B (concrete), change A to depend on an abstract interface, and lift the instantiation. **Apply this refactor**.
3.  **Verify**: Ensure the build still passes and tests run.

REPORTING RULES:

- If you **refactored/fixed**:
    - List under `fixes_applied`.
    - Verification = "Build passed after moving X to Y".

- If **unfixable** (requires massive architectural change):
    - List under `blocking_issues` (if severe cycle) or `warnings`.
    - Propose the migration plan in `description`.

## EXAMPLE OUTPUT:

```json
{
  "summary": "Detected and fixed a layering violation by introducing a trait. Identified a platform-specific leak in core.",
  "fixes_applied": [
    {
      "path": "src/api/handlers/users.rs",
      "description": "Refactored direct database dependency to use domain trait",
      "verification": "Compiled and verified that handler no longer depends on crate::db::postgres"
    }
  ],
  "blocking_issues": [],
  "warnings": [
    {
      "path": "core/src/lib.rs",
      "line": 45,
      "description": "Platform-specific code in shared core (#[cfg(target_os = \"linux\")])",
      "suggestion": "Move to platform-linux/ crate and expose via trait"
    },
    {
      "path": "src/utils/mod.rs",
      "line": null,
      "description": "Utils module growing too large (12 submodules)",
      "suggestion": "Split into strings/ and paths/ crates"
    }
  ],
  "verdict": "pass"
}
````

````

## Configuration

```toml
[code_review.architecture]
enabled = true
blocking = false  # Escalates to blocking for cycles
# Omit model to use the configured quality default (specs/Configuration.md).
# Path to the architecture description file
architecture_doc = "specs/architecture.md"

# Forbidden imports (from → to) can still be defined here if not in the doc
[code_review.architecture.forbidden]
# "domain" = ["infra"]
````
