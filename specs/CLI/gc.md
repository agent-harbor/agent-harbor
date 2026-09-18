# AH CLI: Garbage Collection

[← Back to CLI Overview](README.md)

---

### 13) Garbage Collection (`ah gc ...`)

Commands for garbage-collecting cached resources. Currently supports starting-point cache cleanup.

#### ah gc starting-points

```text
ah gc starting-points [OPTIONS]

DESCRIPTION
  Garbage-collect the starting-points cache. Performs a multi-phase cleanup:

  1. Reconciliation sweep: verifies all records against backing snapshots,
     tombstones any whose snapshot is missing.
  2. Purge tombstoned records past retention period.
  3. Remove orphaned starting points (repository no longer known).
  4. Remove stale starting points exceeding max-age.
  5. Detect and remove corrupted or incomplete starting points.
  6. LRU eviction when total cache size exceeds eviction-threshold.
  7. Per-repo quota eviction for repositories exceeding their size limit.

  Reports space reclaimed broken down by category.

OPTIONS
  --tombstone-retention <DAYS>   How long to keep tombstoned records before
                                 purging (default: 30).
  --max-age <DAYS>               Remove starting points older than this many
                                 days (default: 90).
  --eviction-threshold <BYTES>   Total cache size threshold in bytes to trigger
                                 LRU eviction (default: 53687091200 / 50 GiB).
  --per-repo-quota <BYTES>       Per-repository size limit in bytes
                                 (default: 10737418240 / 10 GiB).
  --dry-run                      Show what would be removed without actually
                                 removing anything.
  --json                         Output results in JSON format.
  --known-repos <URL,...>        Comma-separated list of known repository URLs.
                                 Starting points for repos not in this list are
                                 considered orphaned. If omitted, orphan
                                 detection is skipped.
```

EXAMPLES:

```bash
# Run GC with default settings
ah gc starting-points

# Dry run to preview what would be removed
ah gc starting-points --dry-run

# Custom retention and age limits
ah gc starting-points --tombstone-retention 7 --max-age 30

# JSON output for scripting
ah gc starting-points --json

# Detect and remove orphaned starting points
ah gc starting-points --known-repos https://github.com/org/repo1.git,https://github.com/org/repo2.git
```



---
[← Back to CLI Overview](README.md)
