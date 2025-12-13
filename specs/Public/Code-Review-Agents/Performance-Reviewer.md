---
title: Performance Reviewer
status: Draft
last_updated: 2025-12-13
blocking: conditional
---

# Performance Reviewer

Reviews code changes for algorithmic issues and data structure choices. This reviewer is **conditionally blocking**—only obvious regressions, unbounded growth, or documented hot paths require immediate fixes.

## Rationale

Performance optimization without measurement is often counterproductive. This reviewer follows Knuth's principle: "Premature optimization is the root of all evil (or at least most of it) in programming." Performance suggestions require evidence before being mandatory.

**References:**

- [Donald Knuth on Optimization](https://en.wikiquote.org/wiki/Donald_Knuth)
- [What Every Programmer Should Know About Memory](https://people.freebsd.org/~lstewart/articles/cpumemory.pdf)

## Prompt

```
TOPIC: ALGORITHMS / DATA STRUCTURES / PERFORMANCE

Identify algorithmic or data-structure issues introduced by the diff.

CRITICAL RULE: Do NOT recommend optimizations that reduce readability or maintainability unless there is EVIDENCE the code is in a hot path.

Evidence of hot path:
- Profiling data showing this code in top N
- Benchmark results demonstrating impact
- Clear asymptotic problem (O(n²) on user-controlled input)
- Unbounded resource growth

CHECKLIST - Identify:

1. ASYMPTOTIC REGRESSIONS
   - Nested loops over potentially large collections
   - Repeated database/network calls in loops
   - Repeated serialization/deserialization
   - O(n²) or worse where O(n log n) is achievable

2. UNBOUNDED GROWTH
   - Caches without eviction policy
   - Queues/buffers without size limits
   - Maps that grow forever
   - Retained references preventing GC

3. EXCESSIVE ALLOCATIONS
   - Allocations inside tight loops
   - String building via concatenation in loops
   - Cloning where borrowing would work
   - Creating collections just to iterate once

4. DATA STRUCTURE MISMATCHES
   - Linear search where hash lookup would work
   - Sorted array operations on unsorted data
   - Vec where VecDeque is needed (front operations)
   - HashMap where BTreeMap ordering is needed

OUTPUT RULES:

IF NO EVIDENCE OF HOT PATH:
- Provide suggestion as "Optional—requires measurement"
- Do NOT mark as blocking
- Explain what measurement would be needed

IF CLEAR HOT PATH EVIDENCE:
- Propose simplest optimization that yields most benefit
- Require benchmark/regression guard
- Mark as warning or fail based on severity

IF UNBOUNDED GROWTH:
- Always flag as blocking (this is correctness, not just perf)
- Propose bounded alternative
```

## Example Output

````markdown
## Verdict

`warn`

## Blocking Issues (fail)

- [SEVERITY: high] **src/cache/lru.rs:45** - Unbounded cache growth
  - Evidence:
    ```rust
    pub fn insert(&mut self, key: K, value: V) {
        self.map.insert(key, value);  // No eviction!
    }
    ```
  - Issue: Cache grows forever; will OOM on long-running processes
  - Fix: Add max_size and eviction:
    ```rust
    pub fn insert(&mut self, key: K, value: V) {
        if self.map.len() >= self.max_size {
            self.evict_oldest();
        }
        self.map.insert(key, value);
    }
    ```
  - Note: This is correctness, not just performance

## Warnings (warn)

- [SEVERITY: medium] **src/api/handlers/search.rs:67** - O(n²) in user-controlled loop
  - Evidence:
    ```rust
    for item in items {
        if existing.iter().any(|e| e.id == item.id) {  // Linear search
            continue;
        }
        existing.push(item);
    }
    ```
  - Issue: O(n²) where n is user-controlled (search results)
  - Suggestion: Use HashSet for O(1) lookup:
    ```rust
    let mut seen: HashSet<_> = existing.iter().map(|e| e.id).collect();
    for item in items {
        if seen.insert(item.id) {
            existing.push(item);
        }
    }
    ```

## Suggestions (non-blocking)

- **src/parser/tokenizer.rs:123** - String allocation in loop
  - Evidence: `result.push(format!("{}", token))` inside loop
  - Suggestion: Consider pre-allocating or using `write!` to buffer
  - Status: **Optional—requires measurement**
  - To validate: Run `cargo bench --bench tokenizer` before/after

## Summary

1 blocking issue: Unbounded cache (correctness problem)
1 warning: O(n²) on user input
1 optional suggestion: String allocation (measure first)
````

## Configuration

```toml
[code_review.performance]
enabled = true
blocking = "conditional"  # Only for unbounded growth / obvious regressions
model = "haiku"
timeout = "5m"

# Patterns that suggest hot paths (require more scrutiny)
hot_path_indicators = [
  "loop",
  "iter",
  "for.*in",
  "while",
  "benchmark",
  "perf",
]

# Threshold for "large collection" warnings
large_collection_threshold = 1000
```
