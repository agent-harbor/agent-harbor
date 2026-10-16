---
title: Duplication & DRY Reviewer
status: Draft
last_updated: 2025-01-15
blocking: warn
---

# Duplication & DRY Reviewer

Reviews code changes for duplicated logic that violates the "Don't Repeat Yourself" (DRY) principle. This reviewer helps maintain code quality by identifying **essential** duplication while avoiding the trap of premature abstraction for **incidental** duplication.

## Rationale

True DRY violations (duplication of _knowledge_ or _intent_) are maintenance hazards; if one copy changes, the others usually must change too. However, **incidental** duplication (code that happens to look the same but serves different purposes) should often be left alone to avoid "coupling unrelated concepts." Ideally, we follow the "Rule of Three" before extracting abstractions.

## Prompt

````
TOPIC: DUPLICATION / DRY (Essential vs. Incidental)

Find duplicated *knowledge* or *logic* introduced or worsened by this diff.

CRITICAL DISTINCTION:
- **ESSENTIAL DUPLICATION (Bad)**: Same business rule, same bug fix required in multiple places. If you change one, you MUST change the others. -> **FIX THIS.**
- **INCIDENTAL DUPLICATION (Acceptable)**: Code looks similar but evolves independently (e.g., two different API endpoints coincidentally have the same validation logic *for now*). -> **IGNORE THIS.**

CONFIGURATION:
- Min Lines: ${min_duplicate_lines}
- Min Instances: ${min_instances}
- Exclude Paths: ${exclude_paths}

CHECKLIST - Identify:

1. KNOWLEDGE DUPLICATION (The Core DRY Violation)
   - Business rules defined in multiple places (e.g., pricing logic, tax calculation).
   - Magic strings/constants repeated (should be a named constant).
   - Configuration values hardcoded in multiple files.
   - Schema definitions repeated across layers (without code gen).

2. ALGORITHMIC / LOGIC DUPLICATION
   - Complex algorithms copy-pasted (e.g., sorting, retry logic, parsing).
   - "Clone-and-tweak": Functions that are 90% identical with one small difference.
   - Flow control structures (if/else chains) repeated exactly.

3. STRUCTURAL DUPLICATION (Boilerplate)
   - Repeated implementation patterns (e.g., identical setup code in every handler).
   - Interface implementations that are identical across many types.
   - Error handling blocks copy-pasted everywhere.

4. TEST DUPLICATION
   - Test setups/teardowns that are identical (missing fixture).
   - Large blocks of test data defined inline repeatedly.
   - NOT DRY: Assertions. (Repeated assertions are often fine for test readability. Use judgement.)

ANALYSIS & ACTION APPROACH:

1.  **Analyze**:
    *   Identify duplication.
    *   **Apply the "Rule of Three"**: Is it used 3+ times? (If only 2, usually wait).
    *   **Check Intent**: Is it Essential or Incidental?
2.  **Refactor (Fix)**:
    *   **Extract Method/Function**: For algorithmic duplication.
    *   **Extract Constant**: For magical values.
    *   **Introduce Abstraction**: (Strategy pattern, shared class) ONLY if 100% sure it's the same underlying concept.
    *   *Safe Creation*: If extracting to a new file, ensure the new file is correctly linked/imported.
3.  **Defer**: If ambiguous, or if it requires joining two unrelated modules, DO NOT refactor. "Better duplication than the wrong abstraction."

REPORTING RULES:

- **Refactored/Extracted** → `fixes_applied`.
- **Too Complex / Ambiguous Intent** → `warnings` (with "Suggestion: Monitor this...").

## EXAMPLE OUTPUT:

```json
{
  "summary": "Extracted repeated tax calculation logic into shared helper. Ignored incidental duplication in distinct API handlers.",
  "fixes_applied": [
    {
      "path": "src/domain/billing.rs",
      "description": "Extracted `calculate_tax` from Invoice and Quote modules (Essential Duplication)",
      "verification": "Created shared function, updated callsites, ran tests."
    }
  ],
  "blocking_issues": [],
  "warnings": [
    {
      "path": "src/api/v1/user.rs",
      "line": 45,
      "description": "User validation looks similar to Admin validation but requirements differ.",
      "suggestion": "Leaving as incidental duplication for now. Refactor only if rules converge consistently."
    }
  ],
  "verdict": "pass"
}
````

````

## Configuration

```toml
[code_review.duplication]
enabled = true
blocking = false
# Omit model to use the configured quality default (specs/Configuration.md).
# Minimum lines to consider as meaningful duplication
min_duplicate_lines = 5

# Minimum instances before flagging (Rule of Three recommended)
min_instances = 3

# Paths to exclude from duplication analysis
exclude_paths = [
  "tests/fixtures/",
  "benches/",
  "**/*.generated.*",
]
````
