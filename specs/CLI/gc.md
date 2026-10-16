# AH CLI: Garbage Collection

[← Back to CLI Overview](README.md)

---

## 13) Garbage Collection (`ah gc ...`)

Commands for garbage-collecting cached resources. Currently supports starting-point cache cleanup.

### ah gc starting-points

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

### ah gc agent-home-caches

```text
ah gc agent-home-caches [OPTIONS]

DESCRIPTION
  Report the toolchain caches held inside AH-managed agent homes
  ($AH_HOME/agents/<agent>/): `.cache` and the other default tool-cache
  directories (`.cargo`, `.rustup`, `go`, `.npm`, `.yarn`, `.bun`,
  `.pnpm-store`, `.gradle`, `.m2`) that exist there. Each directory is listed with its
  disk usage and its largest entries two levels deep (for example
  `ah/cargo-target`); hard-linked files are counted once.

  Agent launches keep the developer's cache locations
  (Credentials-Management.md § "Developer Caches In An AH-Managed Home"), so a
  managed home's `.cache` no longer receives build caches. The report ends with
  one `rm -rf` command per entry of an allow-list of rebuildable build caches
  (`ah/cargo-target`, the repository dev shell's build output) and nothing
  else. The dev shell's Cargo home (`ah/cargo-home`) is a complete
  `CARGO_HOME` that can hold `credentials.toml` and installed binaries, so it is
  only listed. The same `.cache` also holds Agent Harbor's own state, listed
  with its size but never suggested: the Git snapshot provider's shadow
  repositories and live session worktrees (`ah/git-shadows`,
  `ah/git-worktrees`) and AgentHarborFS backing stores and mount points
  (`agent-harbor/agentharborfs-*`), which `ah branch rm` reclaims with their
  branch, and VM snapshot metadata, which is kept per VM. The command itself deletes nothing: removing
  anything is the user's decision. Directories that launches still write
  (`.cargo`, `.rustup`, … when the launcher leaves the corresponding variable
  unset) are listed but never suggested for removal.

OPTIONS
  --top <N>   How many of the largest entries to list per directory
              (default: 5).
  --json      Output the report as JSON.
```

---

[← Back to CLI Overview](README.md)
