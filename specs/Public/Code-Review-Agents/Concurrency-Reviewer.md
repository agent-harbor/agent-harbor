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

```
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

OUTPUT RULES:

- For unnecessary complexity → Suggest simpler alternative with rationale

- For correctness issues (deadlock/race) → FAIL with:
  - Exact scenario that triggers the bug
  - Concrete fix

- For "could be simpler" → WARN with:
  - Current design
  - Simpler alternative
  - Tradeoffs

- If simplifying: propose concrete alternative design and explain why it reduces risk
```

## Example Output

````markdown
## Verdict

`warn`

## Blocking Issues (fail)

- [SEVERITY: high] **src/cache/concurrent.rs:45-67** - Potential deadlock
  - Evidence:
    ```rust
    let _guard_a = self.lock_a.lock().unwrap();
    let _guard_b = self.lock_b.lock().unwrap();
    // ...elsewhere...
    let _guard_b = self.lock_b.lock().unwrap();
    let _guard_a = self.lock_a.lock().unwrap();
    ```
  - Issue: Inconsistent lock ordering between two call sites
  - Scenario: Thread 1 holds lock_a, wants lock_b; Thread 2 holds lock_b, wants lock_a → deadlock
  - Fix: Always acquire locks in consistent order (e.g., alphabetical):
    ```rust
    // Both sites:
    let _guard_a = self.lock_a.lock().unwrap();
    let _guard_b = self.lock_b.lock().unwrap();
    ```

## Warnings (warn)

- [SEVERITY: medium] **src/api/handlers.rs:89** - Blocking call in async context
  - Evidence:
    ```rust
    async fn handle_request() {
        let result = std::fs::read_to_string(path)?;  // Blocking!
        // ...
    }
    ```
  - Issue: `std::fs::read_to_string` blocks the async runtime thread
  - Suggestion: Use `tokio::fs::read_to_string` or spawn_blocking:
    ```rust
    let result = tokio::fs::read_to_string(path).await?;
    ```

- [SEVERITY: low] **src/workers/pool.rs** - Unnecessary thread pool
  - Evidence: ThreadPool spawned for tasks that run sequentially
  - Current: 4-thread pool processing queue, but items processed one at a time
  - Simpler: Single thread with loop, or just process inline
  - Tradeoff: Current design allows future parallelism, but adds complexity now

## Suggestions (non-blocking)

- **src/sync/state.rs:34** - Consider removing Arc<Mutex<\_>>
  - Evidence: State is only accessed from one async task
  - Rationale: If single-writer, use Cell/RefCell; if truly shared, document why
  - Note: May be intentional for future multi-access; verify intent

## Summary

1 deadlock (blocking): Fix lock ordering
2 warnings: Blocking in async, unnecessary thread pool
````

## Configuration

```toml
[code_review.concurrency]
enabled = true
blocking = false  # Escalates to blocking for deadlocks/races
model = "sonnet"  # Use stronger model for concurrency analysis
timeout = "10m"

# Patterns that warrant scrutiny
concurrency_patterns = [
  "Mutex",
  "RwLock",
  "channel",
  "spawn",
  "thread::",
  "async fn",
  "tokio::",
  "Arc<",
]
```
