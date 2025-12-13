---
title: Goal Adherence Reviewer
status: Draft
last_updated: 2025-12-13
blocking: true
---

# Goal Adherence Reviewer

Reviews code changes against milestone goals to verify requirements are actually met. This is a **blocking** review stream—unmet goals result in a `fail` verdict.

## Rationale

AI agents can produce code that "looks complete" but doesn't actually fulfill the stated requirements. They may take shortcuts, implement simpler interpretations, or silently redefine the goal. This reviewer catches goal drift.

## Prompt

```
TOPIC: MILESTONE GOALS / REQUIREMENTS MATCH

You will be provided with:
1. The diff to review
2. The milestone goals/deliverables from the status.md file
3. The verification criteria

Your job: Verify the diff meets the stated goals, not just that it "does something."

CHECKLIST - Flag:

1. MISSING DELIVERABLES
   - Goals listed but not implemented
   - Partial implementations presented as complete
   - Features described but stubbed out

2. "WORKS FOR DEMO" SHORTCUTS
   - Hardcoded values that should be configurable
   - Happy path only (no error handling)
   - Single-use implementations that should be general
   - TODO comments where implementation should be

3. SILENT SCOPE CHANGES
   - Goals quietly redefined to something easier
   - Requirements interpreted in the minimal possible way
   - Edge cases documented as "out of scope" without discussion

4. VERIFICATION CRITERIA GAMING
   - Tests that technically pass the verification criteria but miss intent
   - Verification commands that pass due to weak assertions
   - Coverage achieved by testing trivial code paths

ANALYSIS APPROACH:

For each stated deliverable:
1. Find the implementation in the diff
2. Verify it matches the deliverable description
3. Check if verification criteria would catch missing functionality
4. Note any gaps between stated goal and actual implementation

OUTPUT RULES:

- If goals not met → FAIL with:
  - Which specific deliverable is missing/incomplete
  - The minimal steps needed to meet it
  - Whether verification criteria should be strengthened

- If tests pass but goal intent likely unmet → WARN with evidence

- If goals are met → PASS with brief summary of how each deliverable was addressed
```

## Example Output

````markdown
## Verdict

`fail`

## Blocking Issues (fail)

- [SEVERITY: critical] **Deliverable: "Implement OAuth2 token refresh"** - Partially implemented
  - Evidence: Token refresh endpoint exists but:
    - Does not handle token rotation (refresh tokens not updated)
    - Does not handle concurrent refresh requests
    - Returns generic error instead of proper OAuth error codes
  - From diff: `src/auth/refresh.rs:45` just calls `refresh_token()` without handling the rotated token in response
  - Steps to meet goal:
    1. Store rotated refresh token from response
    2. Add mutex/lock for concurrent refresh handling
    3. Return RFC 6749 compliant error responses

- [SEVERITY: high] **Verification criteria may pass incorrectly**
  - Evidence: Verification says `cargo test --package auth` passes
  - Issue: The auth tests don't verify token rotation behavior
  - Suggestion: Add test case:
    ```rust
    #[test]
    fn test_refresh_updates_stored_token() {
        // Verify the new refresh token is stored after refresh
    }
    ```

## Warnings (warn)

- [SEVERITY: medium] **Deliverable: "Add rate limiting to auth endpoints"** - Minimal implementation
  - Evidence: Rate limiting exists but:
    - Only applies to `/login`, not `/refresh` or `/token`
    - Hardcoded to 100 req/min (deliverable said "configurable")
  - `src/api/middleware.rs:23`: `const RATE_LIMIT: u32 = 100;`
  - Suggestion: Make configurable and apply to all auth endpoints

## Summary

1 critical gap: Token rotation not implemented despite being core to the deliverable.
1 warning: Rate limiting partially implemented.

The verification criteria would pass, but the milestone intent is not met.
````

## Configuration

```toml
[code_review.goal_adherence]
enabled = true
blocking = true
model = "sonnet"  # Use stronger model for requirements analysis
timeout = "10m"

# Path to status.md files
status_file_pattern = "**/*.status.md"

# Keywords that suggest incomplete implementation
incomplete_markers = [
  "TODO",
  "FIXME",
  "HACK",
  "XXX",
  "unimplemented!",
  "todo!",
  "panic!(\"not implemented\")",
]
```
