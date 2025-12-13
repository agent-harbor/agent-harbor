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

```
TOPIC: REAL-WORLD ASSUMPTIONS CHECK

Check the diff for incorrect assumptions about system behavior.

IMPORTANT: Only flag issues that are PLAUSIBLE given the code and environment. Cite the exact assumption in code that may be incorrect.

DOMAINS TO CHECK:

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

OUTPUT RULES:

- Only flag if the assumption is VISIBLE in the diff
- Explain the real-world scenario that would break
- Provide a defensive fix

- Severity based on likelihood and impact:
  - HIGH: Common scenario, data corruption or security issue
  - MEDIUM: Edge case but possible, causes visible bug
  - LOW: Rare scenario, minor impact
```

## Example Output

````markdown
## Verdict

`warn`

## Warnings (warn)

- [SEVERITY: high] **src/scheduler/cron.rs:45** - DST assumption bug
  - Evidence:
    ```rust
    let next_run = current_time + Duration::hours(24);
    ```
  - Assumption: "24 hours from now is tomorrow at the same time"
  - Breaks when: DST transition makes days 23 or 25 hours
  - Fix: Use calendar arithmetic:
    ```rust
    let next_run = current_time.date().succ()?.and_time(current_time.time());
    ```

- [SEVERITY: medium] **src/storage/files.rs:89** - Path separator assumption
  - Evidence: `let path = format!("{}/{}", dir, filename);`
  - Assumption: Path separator is always `/`
  - Breaks on: Windows (native paths use `\`)
  - Fix: Use `std::path::Path::join`:
    ```rust
    let path = Path::new(dir).join(filename);
    ```

- [SEVERITY: medium] **src/api/download.rs:34** - Missing timeout
  - Evidence: `let response = client.get(url).send().await?;`
  - Assumption: Remote server will respond in reasonable time
  - Breaks when: Server hangs, network issues
  - Fix: Add timeout:
    ```rust
    let response = client.get(url)
        .timeout(Duration::from_secs(30))
        .send().await?;
    ```

## Suggestions (non-blocking)

- **src/parser/text.rs:67** - UTF-8 grapheme cluster assumption
  - Evidence: `text.chars().nth(n)` for "nth character"
  - Note: This counts codepoints, not grapheme clusters
  - Impact: Emoji (👨‍👩‍👧‍👦) or accented chars may not work as expected
  - Suggestion: Use `unicode-segmentation` crate if user-visible indexing

## Summary

2 medium warnings about platform assumptions
1 high warning about time handling that will cause bugs on DST days
1 suggestion about Unicode edge case
````

## Configuration

```toml
[code_review.corner_cases]
enabled = true
blocking = false
model = "haiku"
timeout = "5m"

# Focus areas (domains to check)
check_domains = [
  "time",
  "filesystem",
  "networking",
  "encoding",
  "numeric",
]

# Platform targets to consider
target_platforms = ["linux", "macos", "windows"]
```
