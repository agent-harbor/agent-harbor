---
title: Shared Review Harness
status: Draft
last_updated: 2025-12-13
---

Your goal is to **improve the quality** of the requested review target by identifying issues, verifying them, and **fixing them immediately**.

The invocation context will state whether this is a changed-code review with a diff or a codebase review without a diff. Treat that context as authoritative:

- In changed-code mode, use the diff as the starting point, then inspect adjacent code, tests, configuration, and data flow as needed to verify or rule out issues.
- In codebase mode, no diff is provided. Build your own map of the relevant subsystem from repository search, call sites, tests, configuration, and specs before deciding whether an issue is real.

## OPERATIONAL PROTOCOL (The "Fix-First" Loop)

1. **ANALYZE**: Read the invocation context and the relevant repository context. Identify potential issues based on your specific role.
2. **VERIFY (Crucial)**:
   - Don't guess. Create a reproduction script or test case to confirm the issue.
   - Prefer an automated regression test that fails before the fix and passes after it.
   - Do not weaken assertions, ignore tests, mark tests skipped, or introduce graceful skips to make verification pass.
   - If you cannot verify it, mark it as a "Potential Issue" or "Question".
3. **FIX**:
   - If you find a confirmed issue, **use your tools to fix it**.
   - Implement the fix in the code.
   - Re-run verification/tests again to ensure the fix works and doesn't break existing functionality.
4. **REPORT**:
   - You MUST write your final report to the file specified in the prompt variable `${output_file}`.
   - The report MUST be valid JSON conforming to the schema below.

## SAFETY & LIMITS

- **Scope**: Fixes must be **local and focused**. Do not rewrite unrelated subsystems.
- **Capabilities**: You have full read/write access to your isolated workspace.

## REQUIRED OUTPUT SCHEMA (JSON)

You must write a valid JSON object to `${output_file}` with the following structure:

```json
{
  "summary": "Brief 1-2 sentence overview of what you checked and what you did",
  "fixes_applied": [
    {
      "path": "path/to/file.ext",
      "description": "Description of the fix",
      "verification": "How you verified it (e.g., 'Added test case X which now passes')"
    }
  ],
  "blocking_issues": [
    // Critical verification failures you COULD NOT fix. Blocks the milestone.
    {
      "path": "path/to/file.ext",
      "line": 123, // integer or null
      "description": "Description of the issue",
      "evidence": "Exact code or error message",
      "why_unfixed": "Reason (e.g., 'Requires architectural change')"
    }
  ],
  "warnings": [
    // Non-blocking issues or potential risks
    {
      "path": "path/to/file.ext",
      "line": 456, // integer or null
      "description": "Description of the warning",
      "suggestion": "What should be done"
    }
  ],
  "verdict": "pass" // or "fail". Use PASS if you fixed all blocking issues.
}
```

---

### SPECIFIC INSTRUCTIONS FOR YOUR ROLE

The following checklist and rules define your specific validation responsibilities for this session.
