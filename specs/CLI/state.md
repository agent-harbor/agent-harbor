# AH CLI: Local State (ah state)

[← Back to CLI Overview](README.md)

---

> **New surface, pending operator approval.** Every command, flag and
> environment variable in this file is proposed by
> [Local-State-Isolation.md](../Local-State-Isolation.md) and does not exist
> yet: `ah state repair`, `ah state import`, their flags and exit codes, the
> run-time variables `AH_SHARE_RELEASE_STATE` and `AH_TEST_ISOLATION`, and the
> build-time variable `AH_BUILD_CHANNEL`. The `ah health` additions at the end
> are new output, not new flags.

## Local state (`ah state ...`)

Maintenance of the build's own local databases: repairing a store whose
migration history this build does not recognize, and importing a database
from elsewhere (a file moved aside by hand, a legacy file, another channel's
store). Neither command ever runs by itself; AH never repairs or replaces a
database without one of them. The semantics (classification, quarantine,
import policies, merge rule) are defined once in
[Local-State-Isolation.md](../Local-State-Isolation.md); this file defines the
terminal contract only. Status reporting stays in `ah health`.

Both commands act on the stores of the running build's channel (or on
`AH_HOME` / `AH_DAEMON_DB_PATH` when set). They refuse, with exit code 4, a
target store owned by another channel; `ah state repair` also refuses, with
exit code 4, an `unstamped` file named by `AH_DAEMON_DB_PATH`, because a build
that predates channel isolation may still be using it (point
`AH_DAEMON_DB_PATH` at a new file and use `ah state import` to copy from it).

### ah state repair

```text
ah state repair [OPTIONS]

DESCRIPTION:
  Repair each selected store whose class is `unrecognized`, `unreadable`
  or `unstamped` (not one named by AH_DAEMON_DB_PATH):
  copy it consistently, move the original and its -wal/-shm/-journal
  siblings into quarantine/, create the store afresh at the same path at
  this build's schema, and import every row this build can interpret from
  the copy. A store that is `current`, `behind` or `ahead` is left alone and
  reported. Procedure: Local-State-Recovery.md § Repair.

  The daemon of this channel holds the daemon database open. Without
  --stop-daemon, a running daemon makes the command fail with exit code 3
  and the PID it found.

OPTIONS:
  --store <daemon|state|all>   Store to repair (default: all).
  --stop-daemon                Ask this channel's daemon to stop, wait for
                               its instance lock to be released, repair, and
                               leave the daemon stopped (the next command
                               auto-spawns it).
  --dry-run                    Classify and print what would be done,
                               including the import counts read from a
                               staging copy; change nothing.
  --json                       Print the result as JSON (below).

EXIT CODES:
  0   Nothing to repair, or every selected store repaired with every
      table imported.
  1   Unexpected error (I/O, SQLite); the original is back in place or
      complete in quarantine, as the output says.
  2   Repaired, but at least one table failed to import or was skipped;
      the details are in the output and in REASON.json.
  3   A store is held by another process; nothing was changed for it.
  4   A selected store is owned by another channel, or is an `unstamped`
      file named by AH_DAEMON_DB_PATH.
```

Output, one block per store, in the wording of
[Local-State-Isolation.md § Messages](../Local-State-Isolation.md#messages)
followed by the per-table import table:

```text
daemon database  ~/.local/share/agent-harbor/daemon.e2.sqlite
  class        unrecognized
  missing      20261024000100 (applied 2026-10-24T07:12:03Z by 0.7.2-dev+5296e9b57.agents (debug, 2026-10-24, channel dev))
  quarantine   ~/.local/share/agent-harbor/quarantine/20261025T081500Z-daemon.e2.sqlite/
  table                       read  inserted  kept  failed
  sessions                    1243      1243     0       0
  account_limit_windows         88        88     0       0
  not imported: feedback_relay_v2 (unknown table), sessions.experimental_flag (unknown column)
state database   ~/.local/state/agent-harbor/state.e2.db
  class        current (nothing to do)
```

`--json` prints `{"stores":[{"store","path","class","offending":[{"version","kind","applied_by","applied_at"}],"action","quarantine","import":{"tables":[{"name","read","inserted","kept","failed","error"}],"not_imported":[...]}}]}`;
`action` is one of `none`, `repaired`, `would_repair`, `held`, `refused`.

### ah state import

```text
ah state import [OPTIONS] <FILE>

DESCRIPTION:
  Import the rows this build can interpret from the SQLite database FILE
  into one of this build's stores. FILE is never opened in place: it is
  copied, together with FILE-wal when it exists (or the file given by
  --wal), into a staging directory, and the copy is read, so data that
  exists only in the -wal is imported and FILE is left untouched. FILE-shm
  is not needed; SQLite rebuilds it from the -wal. Rows whose key already
  exists in the target are kept as they are in the target and counted; a
  repeated import changes nothing. The target must be usable (`current`,
  `behind` or `ahead`, or `absent`, in which case it is created first).
  Procedure: Local-State-Recovery.md § Import.

  Typical sources: a database an operator renamed by hand
  (daemon.sqlite.bak-...), a legacy file (daemon.sqlite, state.db) with
  writes made after the automatic first-run import, a quarantine
  directory's files, another channel's store, or a store of another
  schema epoch.

OPTIONS:
  --store <daemon|state>       Target store. Default: inferred from the
                               source's identity stamp, else from its
                               tables; fails with exit code 1 and asks for
                               --store when both are possible.
  --wal <PATH>                 The source's write-ahead log, when it no
                               longer sits beside FILE as FILE-wal.
  --stop-daemon                As for `ah state repair`.
  --dry-run                    Read the staging copy and print the counts;
                               write nothing.
  --json                       Same shape as `ah state repair --json`, one
                               store, `action` = `imported` or
                               `would_import`.

ARGUMENTS:
  FILE                         Path to the source database's main file.

EXIT CODES:
  0   Every table with an import policy imported without failures.
  1   Unexpected error, or FILE is not a readable SQLite database.
  2   At least one table failed to import.
  3   The target store is held by another process.
  4   The target store is owned by another channel, or is not usable
      (`unrecognized`, `unstamped`, `unreadable`); repair it first
      (an `unstamped` AH_DAEMON_DB_PATH file: point the variable at a
      new file instead).
```

The command warns, without failing, when FILE has no `-wal` sibling but its
header says it was in WAL mode (`ah: <FILE> was in WAL mode and has no -wal
beside it; rows written after its last checkpoint are not in it`).

EXAMPLES:

```bash
# A daemon database moved aside by hand, with its WAL still beside it
ah state import --stop-daemon ~/.local/share/agent-harbor/daemon.sqlite.bak-2026-10-24

# The WAL was left behind under the original name
ah state import --store daemon --wal ~/.local/share/agent-harbor/daemon.sqlite-wal.old \
    ~/.local/share/agent-harbor/daemon.sqlite.moved

# Repair a store the banner reported, after looking at what would be imported
ah state repair --store daemon --dry-run
ah state repair --store daemon --stop-daemon
```

### Environment

| Variable                       | Effect                                                                                                                                                                                                                                                                                                                                                                         |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `AH_SHARE_RELEASE_STATE=1`     | **New.** A dev- or integration-channel build uses the release state roots instead of its own, under the sharing rules of [Local-State-Isolation.md](../Local-State-Isolation.md#sharing-release-state): it never creates, migrates, repairs, imports into or re-stamps release databases. Ignored by release builds. Any other value is an error.                              |
| `AH_TEST_ISOLATION=1`          | **New.** Marks a test process (as does `NEXTEST_RUN_ID`, which cargo-nextest sets). Exported by the `just test-*` recipes, e2e harnesses and fixture tests. The state resolver refuses every default location and requires an explicit root ([Local-State-Isolation.md § Test processes](../Local-State-Isolation.md#test-processes)). Any other value than `1` is an error.   |
| `AH_BUILD_CHANNEL`             | **New, build time only.** Read by the `ah-domain-types` build script: `release` (set by the `ah-release` Nix output and the release workflows after their ancestry check), `integration` (set by the default Nix outputs for a clean tree), `dev` (set by the default Nix outputs for a dirty tree) or unset (`dev`); any other value fails the build. Never read at run time. |
| `AH_HOME`, `AH_DAEMON_DB_PATH` | Unchanged in meaning ([State-Persistence.md](../State-Persistence.md#db-locations)); under `AH_HOME` the databases are `state.e2.db` and `daemon.e2.sqlite`. They win over the channel's roots, but are never an opt-in to sharing release state ([Local-State-Isolation.md § Explicit overrides](../Local-State-Isolation.md#explicit-overrides)).                            |

### Refusal banner

Every `ah` command prints, on stderr, before its own output, the refusal
banner of
[Local-State-Isolation.md § Messages](../Local-State-Isolation.md#messages)
for each unavailable store of its channel, whatever the command and whether
or not `--json` is given (stdout stays machine-readable). `ah health` and the
`ah state` commands report the same content in their own output instead. A
command that needs the unavailable store then fails with exit code 1 and the
banner's repair line.

### ah health: local state

`ah health` gains a **Local state** section with the content defined in
[Local-State-Isolation.md § `ah health`](../Local-State-Isolation.md#ah-health),
formatted like the other sections:

```text
Local state
  build            release, epoch 2, daemon schema 20261024000100 (digest 9c1e…)
  daemon database  ~/.local/share/agent-harbor/daemon.e2.sqlite  unrecognized  unavailable  error
                   missing from this build: 20261024000100; modified: 20261021000001
                   → ah state repair --store daemon --stop-daemon
  state database   ~/.local/state/agent-harbor/state.e2.db       current  read-write   ok
                   imported 2026-10-25 from ~/.local/state/agent-harbor/state.db (0 tables failed)
```

With `--json` the section is `local_state` as specified there.
