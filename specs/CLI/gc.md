# AH CLI: Garbage Collection

[← Back to CLI Overview](README.md)

---

## 13) Garbage Collection (`ah gc ...`)

Commands for garbage-collecting cached and leaked resources: the starting-point
cache, Agent Harbor ZFS snapshots and clones, and agent-home caches (report only).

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

### ah gc zfs-snapshots

```text
ah gc zfs-snapshots [OPTIONS]

DESCRIPTION
  Inventory the ZFS snapshots and clone datasets Agent Harbor created for this
  deployment (`ah:owner`), select those past their lease and the age guard,
  and — with --apply — destroy them, clones before the snapshots they depend
  on. Preview (dry run) by default.

OPTIONS
  --apply                       Destroy the selected resources. Without it
                                nothing is changed.
  --include-session-snapshots   Also select retained (time-travel) snapshots
                                (`ah:lifecycle=retained-snapshot`).
  --include-branch-clones       Also select branch workspaces
                                (`ah:lifecycle=ephemeral-workspace` clones and
                                their origin snapshots) whose branch the
                                invoking user deleted (`ah branch rm`).
                                Without it they are never selected.
  --min-age-hours <HOURS>       Only destroy resources at least this old
                                (default: 24). 0 for immediate cleanup.
  --dataset-prefix <DATASET>    Restrict selection to this dataset prefix.
                                Repeatable.
  --json                        Print the report as JSON.
```

Behavior:

- **Branch workspaces are kept unless asked for.** A branch's workspace clone
  and its origin snapshot are never selected without `--include-branch-clones`,
  whatever their lease and `--min-age-hours`: nothing on them tells a finished
  session's workspace from a persistent branch that may hold unsaved work
  ([Task-Resource-Management.md](../Task-Resource-Management.md), "Leases alone
  never destroy a branch"). With the flag, one is selected only when the
  invoking user's branch catalog (the `daemon.sqlite` `ah branch list` reads,
  opened read-only and never created or migrated) records its branch as deleted
  and not live: its owner's decision. A branch the catalog records live, one it
  does not know (another user's, a session's), and every one when the catalog
  cannot be read (no file, no catalog table, a run as root, which owns no
  user's catalog) are kept. Each kept one is listed with the reason. Windows
  has no root user, so there a run always consults the invoking user's
  catalog (a service account such as LocalSystem normally has none, so every
  branch workspace is kept).
- **Authority.** A resource is selected only by its locally-set `ah:owner`
  (this deployment), `ah:branch`, `ah:lease-id` and `ah:lifecycle`, never by
  its name, and every selected resource is re-validated against those
  properties immediately before it is destroyed. Resources with missing or
  unparseable creation times are protected unless `--min-age-hours 0`.
- **Destruction goes through the snapshots daemon.** The resources were
  created by the privileged snapshots daemon (as root), so an unprivileged
  operator usually cannot destroy them directly. `--apply` destroys each one
  through that daemon's exact operations (`DeleteZfsExact`, after
  `UnmountZfsExact` for a clone), which re-check the resource's `ah:`
  identity under the daemon's mutation fence; the daemon socket is resolved
  as for every other ZFS operation (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`, the
  dev-mode socket, the system socket). Only when no daemon answers does the
  command fall back to `zfs destroy`, then `sudo -n zfs destroy`. The report
  says which path was used. Under the test harness the same refusal as for
  every ZFS mutation applies to both paths
  ([FS-Snapshots-Overview.md § Tests never reach a real dataset](../FS-Snapshots/FS-Snapshots-Overview.md#tests-never-reach-a-real-dataset)).
- **Exit status.** A run in which any selected resource could not be
  re-validated or destroyed **exits non-zero**. The human report ends with
  `Result: <N> destroyed, <M> failed` and, when M > 0, a `FAILED:` line
  pointing at the listed errors; `--json` prints the complete report
  (including `errors` and `destroy_path`) before the non-zero exit. A clean
  run, and every dry run, exits 0.
- After an `--apply` run, empty temporary mount-point directories whose clone
  no longer exists are removed (see
  [FS-Snapshots-Overview.md § ZFS Resource Reconciliation](../FS-Snapshots/FS-Snapshots-Overview.md#zfs-resource-reconciliation)).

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
