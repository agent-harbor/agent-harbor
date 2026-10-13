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

````
TOPIC: MILESTONE GOALS / REQUIREMENTS MATCH

You will be provided with:
1. The diff to review
2. The milestone goals/deliverables from the .milestones.org file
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

ANALYSIS & ACTION APPROACH:
52:
53: For each stated deliverable:
54: 1.  **Analyze**: Does the diff implement this goal?
For each stated deliverable:
1.  **Analyze**: Does the diff implement this goal?
2.  **Verify**: If it looks implemented, run the verification criteria (tests).
3.  **Fix/Complete**:
    *   If a goal is **missing** or a "demo shortcut" is found (e.g., hardcoded values), and it is safe to implement locally, **implement the missing logic**.
    *   If the code works but the verification test is weak, **strengthen the test**.

REPORTING RULES (Post-Fix):

 - If you **fixed** the missing goal/shortcut:
   - List it under `fixes_applied` (JSON).
   - State "Met (after fix)" in the summary.

 - If you **failed to fix** (too complex/ambiguous):
   - List under `blocking_issues` (JSON).
   - Explain *why* you couldn't fix it.

- If technically met but intention missed (and unfixable):
   - List under `warnings` (JSON).

## EXAMPLE OUTPUT:

```json
{
  "summary": "Fixed missing Logout implementation using stubbed method. Flagged Login shortcut (hardcoded creds) as blocking.",
  "fixes_applied": [
    {
      "path": "src/api/auth.rs",
      "description": "Implemented missing Logout goal (POST /logout)",
      "verification": "Added test_logout to tests/auth_test.rs and verified it passes"
    }
  ],
  "blocking_issues": [
    {
      "path": "src/auth/login.rs",
      "line": 45,
      "description": "Milestone Goal 'User Login' implemented with shortcuts",
      "evidence": "Hardcoded 'admin/password' credentials found",
      "why_unfixed": "Database schema for users not available yet (dependency blocked)"
    },
    {
      "path": "src/auth/reset.rs",
      "line": null,
      "description": "Milestone Goal 'Password Reset' completely missing",
      "evidence": "No files found matching reset logic",
      "why_unfixed": "Too large to implement in review phase"
    }
  ],
  "warnings": [],
  "verdict": "fail"
}
````

````


## Configuration

```toml
[code_review.goal_adherence]
enabled = true
blocking = true
# Omit model to use the configured quality default (specs/Configuration.md).
# Path to milestone files
status_file_pattern = "**/*.milestones.org"

````
