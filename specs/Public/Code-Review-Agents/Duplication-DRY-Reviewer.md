---
title: Duplication & DRY Reviewer
status: Draft
last_updated: 2025-12-13
blocking: warn
---

# Duplication & DRY Reviewer

Reviews code changes for duplicated logic that could be extracted into shared abstractions. This is a **warning-level** review stream that helps maintain code quality without blocking progress.

## Rationale

Code duplication increases maintenance burden and bug surface area. However, premature abstraction can be worse than duplication. This reviewer identifies meaningful duplication while respecting the "Rule of Three" and avoiding abstraction for its own sake.

## Prompt

```
TOPIC: DUPLICATION / DRY

Find duplicated logic introduced or worsened by this diff.

CHECKLIST - Identify:

1. CLONE-AND-TWEAK FUNCTIONS
   - Functions that differ only in small details
   - Copy-pasted code with minor modifications
   - Parallel implementations that should share logic

2. REPEATED VALIDATION/PARSING
   - Similar validation logic in multiple modules
   - Repeated parsing patterns (dates, URLs, configs)
   - Duplicated error message construction

3. PLATFORM-SPECIFIC DUPLICATION
   - Copy-pasted implementations for different platforms
   - Conditional compilation blocks with mostly-identical code
   - Platform adapters that could share a core abstraction

4. TEST DUPLICATION
   - Nearly identical test cases
   - Repeated test setup/teardown that could be fixtures
   - Copy-pasted assertion patterns

OUTPUT RULES:

- Consider the "Rule of Three": minor duplication (2 instances) may be acceptable
- Only flag duplication that:
  - Spans 5+ lines of meaningful logic
  - Exists in 3+ places, OR
  - Is in a critical path where divergence would cause bugs

- When proposing extraction:
  - Provide a clean API boundary
  - Show how callers would change
  - Estimate reduction in total code

- If abstraction would be PREMATURE:
  - Mark as "suggestion" not "warning"
  - Explain why waiting is acceptable
  - Suggest what trigger would justify extraction

PREMATURE ABSTRACTION SIGNALS:
- Only 2 instances exist
- The "common" code would need many parameters/flags
- The duplication is in test code that benefits from explicitness
- The similar code serves genuinely different purposes
```

## Example Output

````markdown
## Verdict

`warn`

## Warnings (warn)

- [SEVERITY: medium] **src/api/v1/\*.rs** - Repeated request validation pattern
  - Evidence: Same validation logic appears in:
    - `src/api/v1/users.rs:34-45`
    - `src/api/v1/projects.rs:28-39`
    - `src/api/v1/tasks.rs:41-52`
  - Pattern:
    ```rust
    let user_id = headers.get("X-User-ID")
        .ok_or(ApiError::MissingHeader("X-User-ID"))?;
    let tenant_id = headers.get("X-Tenant-ID")
        .ok_or(ApiError::MissingHeader("X-Tenant-ID"))?;
    // ... validation continues
    ```
  - Suggestion: Extract to middleware or shared extractor:

    ```rust
    // src/api/extractors.rs
    pub struct AuthContext {
        pub user_id: UserId,
        pub tenant_id: TenantId,
    }

    impl FromRequestParts for AuthContext { ... }
    ```

  - Impact: ~45 lines reduced, single point of maintenance for auth logic

## Suggestions (non-blocking)

- **tests/integration/\*.rs** - Similar test setup in 4 files
  - Evidence: `setup_test_db()` pattern repeated with minor variations
  - Rationale: Could use shared test fixtures
  - Note: Test explicitness may justify keeping separate—consider after test suite stabilizes

## Summary

1 warning about request validation duplication that should be extracted.
Test duplication noted but acceptable for now.
````

## Configuration

```toml
[code_review.duplication]
enabled = true
blocking = false
model = "haiku"
timeout = "5m"

# Minimum lines to consider as meaningful duplication
min_duplicate_lines = 5

# Minimum instances before flagging
min_instances = 3

# Paths to exclude from duplication analysis
exclude_paths = [
  "tests/fixtures/",
  "benches/",
]
```
