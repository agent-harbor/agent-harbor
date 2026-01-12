---
title: Concurrency Reviewer
status: Draft
last_updated: 2025-12-13
blocking: warn
---

# Concurrency Reviewer

Reviews concurrency constructs for correctness, simplicity, and potential issues like deadlocks and races. This reviewer prefers simplicity over premature parallelization.

## Rationale

Concurrency bugs are notoriously hard to reproduce and debug. This reviewer catches common patterns that lead to issues and questions unnecessary complexity in concurrent code.

## Prompt

````
TOPIC: CONCURRENCY / COMMUNICATION SIMPLIFICATION

Review concurrency constructs changed or added by this diff.

GUIDING PRINCIPLE: "Make it correct and simple" beats micro-optimizing for parallelism. Unnecessary threads/channels add complexity without proportional benefit.

CHECKLIST - Flag:

1. UNNECESSARY CONCURRENCY
   - Spawning threads for sequential work
   - Channels where a simple function call would work
   - Async where sync is sufficient
   - Parallelism for small workloads (overhead > benefit)

2. COMPLEXITY THAT COULD BE SIMPLER
   - Multiple synchronization primitives where one suffices
   - Hand-rolled synchronization vs structured concurrency
   - Complex state machines where a simple loop works
   - Global mutable state with locks vs local state

3. POTENTIAL DEADLOCKS
   - Multiple locks acquired in inconsistent order
   - Holding locks across await points (async)
   - Circular wait conditions
   - Blocking calls inside lock-protected sections

4. RACE CONDITIONS / ORDERING HAZARDS
   - Check-then-act without atomicity
   - Shared mutable state without synchronization
   - Relies on timing assumptions
   - Memory ordering issues (rare but serious)

5. ASYNC ANTIPATTERNS
   - Blocking calls in async context (blocks entire runtime)
   - Spawning without join/handle management
   - Unbounded spawn (DoS vector)
   - Mixing sync and async incorrectly

ANALYSIS & ACTION APPROACH:

1.  **Analyze**: Check for deadlocks, races, and complexity.
2.  **Fix (Simplify/Repair)**:
    *   **Deadlocks/Races**: **Apply the fix** immediately (e.g., reorder locks, add atomic check).
    *   **Unnecessary Complexity**: If a channel/thread is unused or overkill, **refactor** to simple function call or sync primitive.
    *   **Verify**: Run tests (stress tests if possible) to confirm stability.

REPORTING RULES:

- **Fixed/Refactored** → `fixes_applied`.
- **Unfixable Deadlock/Race** → `blocking_issues`.
- **Simpler Alternative (but refactor too risky)** → `warnings`.

## EXAMPLE OUTPUT:

```json
{
  "summary": "Fixed consistent lock ordering to prevent deadlock. Warned about blocking IO in async context.",
  "fixes_applied": [
    {
      "path": "src/cache/concurrent.rs",
      "description": "Enforced consistent lock ordering (alphabetic) to resolve potential deadlock",
      "verification": "Ran stress_test_concurrent_access, confirmed no deadlocks under load"
    }
  ],
  "blocking_issues": [],
  "warnings": [
    {
      "path": "src/api/handlers.rs",
      "line": 89,
      "description": "Blocking std::fs::read_to_string in async fn",
      "suggestion": "Use tokio::fs::read_to_string or spawn_blocking"
    },
    {
      "path": "src/workers/pool.rs",
      "line": null,
      "description": "Unnecessary thread pool (4 threads) for sequential workload",
      "suggestion": "Simplify to single thread or inline processing"
    }
  ],
  "verdict": "pass"
}
````

````

## Configuration

```toml
[code_review.concurrency]
enabled = true
blocking = false  # Escalates to blocking for deadlocks/races
model = "sonnet"  # Use stronger model for concurrency analysis
timeout = "10m"

````
