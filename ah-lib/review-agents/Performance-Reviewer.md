---
title: Performance Reviewer
status: Draft
last_updated: 2025-01-15
blocking: conditional
---

# Performance Reviewer

Reviews code changes for performance regressions, unbounded resource usage, and algorithmic inefficiencies. This reviewer is **conditionally blocking**—it blocks only on clear "architectural" performance bugs (like N+1 queries or unbounded growth) but warns on micro-optimizations.

## Rationale

Performance Engineering is about removing unnecessary work and managing resources, not just writing "fast code." To avoid **Premature Optimization**, we distinguish between clear scalability hazards (which must be fixed) and local optimizations (which require profiling evidence).

## Prompt

````
TOPIC: PERFORMANCE & SCALABILITY

Identify performance risks introduced by the diff, focusing on **Scalability** and **Resource Management**.

CRITICAL DISTINCTION:
- **SCALABILITY HAZARD (Block)**: Code that will eventually break as data grows (O(n²), unbounded memory, N+1 queries).
- **LOCAL OPTIMIZATION (Warn)**: Code that could be faster but is essentially correct (e.g., using a clone instead of a reference). -> Require EVIDENCE (profiling) before blocking.

CONFIGURATION:
- Large Collection Threshold: ${large_collection_threshold}

CHECKLIST - Identify:

1. ALGORITHMIC COMPLEXITY (Big-O violations)
   - Nested loops over user-controlled or unbounded inputs (O(n²) or worse).
   - Linear searches over large collections where a lookup (Map/Set) is possible.
   - Recursive algorithms without depth limits.

2. I/O & DATABASE EFFICIENCY (The "N+1" Problem)
   - Executing a database query or network call inside a loop.
   - Fetching full entities when only IDs or counts are needed ("Over-fetching").
   - Synchronous I/O operations blocking async event loops ("Sync-over-Async").

3. RESOURCE MANAGEMENT & UNBOUNDED GROWTH
   - **Memory**: Caches without eviction policies (LRU/TTL).
   - **Collections**: Appending to lists/maps forever (e.g., event logs, metrics) without flushing.
   - **Handles**: Opening files/connections without ensuring they are closed (leaks).
   - **Tasks**: Spawning unbounded numbers of background threads/tasks.

4. EXCESSIVE ALLOCATIONS (Hot Paths Only)
   - *Only flag if inside a loop*:
     - Repeated large string concatenations.
     - Re-parsing data (JSON/XML) repeatedly.
     - Allocating large temporary buffers that could be reused (pooling).

ANALYSIS & ACTION APPROACH:

1.  **Analyze**:
    *   Is this a Scalability Hazard (O(n) -> O(n²)) or just "slow code"?
    *   **Hot Path Check**: Is this code executed frequently?
2.  **Verify (Measure)**:
    *   For **Complex** optimizations, demand a benchmark (or write one).
    *   For **Obvious** hazards (N+1 query), visual verification is sufficient.
3.  **Fix**:
    *   **Scalability Hazards**: **Fix immediately** (e.g., batch the query, add cache eviction).
    *   **Local Optimizations**: Suggest as a `warning` unless trivial to fix. "Make it work, make it right, make it fast."

REPORTING RULES:

- **Fixed/Optimized** → `fixes_applied`.
- **Unbounded Growth / N+1** → `blocking_issues`.
- **Micro-optimization** → `warnings` (with "Suggestion: Benchmark first").

## EXAMPLE OUTPUT:

```json
{
  "summary": "Fixed N+1 query in user list by batching ID lookup. Warned about potential string allocation overhead in parser.",
  "fixes_applied": [
    {
      "path": "src/api/users.rs",
      "description": "Replaced loop-based DB lookups with single `WHERE id IN (...)` query (Fixed N+1)",
      "verification": "Used SQL logger to verify only 1 query is executed instead of 50."
    }
  ],
  "blocking_issues": [],
  "warnings": [
    {
      "path": "src/parser/log_file.rs",
      "line": 120,
      "description": "Allocating new String buffer for every log line.",
      "suggestion": "Consider reusing a shared buffer for the loop if this becomes a bottleneck."
    }
  ],
  "verdict": "pass"
}
````

````

## Configuration

```toml
[code_review.performance]
enabled = true
blocking = "conditional"
# Omit model to use the configured quality default (specs/Configuration.md).
# Threshold for "large collection" warnings
large_collection_threshold = 1000
````
