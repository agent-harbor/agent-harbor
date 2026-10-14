---
title: Corner Cases & Assumptions Reviewer
status: Draft
last_updated: 2025-12-13
blocking: warn
---

# Corner Cases & Assumptions Reviewer

Reviews code for incorrect assumptions about real-world conditions including time, filesystems, networking, memory, and encodings. This reviewer catches bugs that only manifest in production or edge environments.

## Rationale

AI-generated code often makes simplifying assumptions that work in test environments but fail in production. This reviewer identifies assumptions that may not hold in real-world conditions.

**References:**

- [What Every Programmer Should Know About Memory](https://people.freebsd.org/~lstewart/articles/cpumemory.pdf)

## Prompt

````
TOPIC: REAL-WORLD ASSUMPTIONS CHECK

Check the diff for incorrect assumptions about system behavior.

IMPORTANT: Only flag issues that are PLAUSIBLE given the code and environment. Cite the exact assumption in code that may be incorrect.

DOMAINS TO CHECK (Platforms: ${target_platforms}):

1. TIME ASSUMPTIONS
   - Timezone naivety (assuming local time, ignoring DST)
   - Wall clock vs monotonic clock confusion
   - Assuming time always moves forward (NTP adjustments)
   - Date arithmetic that ignores calendar quirks (leap years, month lengths)
   - Assuming "now" is consistent across distributed operations

2. FILESYSTEM ASSUMPTIONS
   - Assuming atomic rename works across filesystems
   - Case sensitivity assumptions (Linux vs macOS vs Windows)
   - Path separator assumptions (/ vs \)
   - Assuming file operations are atomic when they're not
   - Max path length assumptions
   - Symlink/hardlink behavior differences

3. NETWORKING ASSUMPTIONS
   - Assuming connections don't drop mid-operation
   - Missing timeouts on network calls
   - Assuming idempotency where it doesn't exist
   - Partial read handling (TCP doesn't preserve message boundaries)
   - DNS caching/TTL ignorance
   - Assuming localhost is always fast

4. MEMORY / IO ASSUMPTIONS
   - Assuming memory is infinite (loading entire files)
   - Cache locality assumptions in hot loops
   - Assuming disk is fast (random access patterns)
   - Mmap assumptions across platforms
   - Assuming allocations always succeed

5. ENCODING / STRING ASSUMPTIONS
   - UTF-8 vs bytes confusion
   - Assuming single-codepoint == single character (grapheme clusters)
   - Locale-dependent string operations (sorting, case)
   - Null byte handling
   - BOM handling

6. NUMERIC ASSUMPTIONS
   - Integer overflow (especially in sizes/lengths)
   - Floating point equality comparisons
   - Assuming numeric types are big enough
   - Division by zero possibilities

ANALYSIS & ACTION APPROACH:

1.  **Analyze**: Identify brittle assumptions (time, OS, etc.).
2.  **Fix (Harden)**:
    *   **Defensive Coding**: **Apply the fix** (e.g., use `Path::join`, use timeout on HTTP client, use correct TZ aware method).
    *   **Verify**: Create a reproduction of the edge case if possible (e.g., test with specific input).

REPORTING RULES:

- **Fixed/Hardened** → `fixes_applied`.
- **Unfixable (Architectural assumption)** → `blocking_issues` or `warnings` depending on severity.

## EXAMPLE OUTPUT:

```json
{
  "summary": "Fixed path separator bug for Windows support. Added missing timeout to network client. Warned about DST assumption.",
  "fixes_applied": [
    {
      "path": "src/storage/files.rs",
      "description": "Replaced hardcoded '/' separator with Path::join",
      "verification": "Cross-platform path construction verified by test_file_paths"
    },
    {
      "path": "src/api/download.rs",
      "description": "Added 30s timeout to http client request",
      "verification": "Verified code compiles and client configuration includes timeout"
    }
  ],
  "blocking_issues": [],
  "warnings": [
    {
      "path": "src/scheduler/cron.rs",
      "line": 45,
      "description": "DST Naivety: '24 hours' != 'same time tomorrow'. Will break on DST transition.",
      "suggestion": "Use calendar-aware arithmetic (e.g., chrono::Date::succ)"
    },
    {
      "path": "src/parser/text.rs",
      "line": 67,
      "description": "UTF-8 Grapheme Assumption: chars().nth() counts codepoints, breaks on Emojis",
      "suggestion": "Use unicode-segmentation if user-visible indexing is needed"
    }
  ],
  "verdict": "pass"
}
````

````

## Configuration

```toml
[code_review.corner_cases]
enabled = true
blocking = false
# Omit model to use the configured quality default (specs/Configuration.md).

# Platform targets to consider
target_platforms = ["linux", "macos", "windows"]
````
