# AH CLI: Local Databases (ah db)

[← Back to CLI Overview](README.md)

---

> **Surface status.** `ah db repair` and `ah db import` (the commands, named
> `ah db` instead of `ah state`) were approved by the operator on 2026-10-25
> ("The `ah state` commands are fine. I think `ah db` may be a better name
> though"). Their flags and exit codes as revised here, the run-time variables
> `AH_SHARE_RELEASE_STATE` and `AH_TEST_ISOLATION`, the build-time variable
> `AH_BUILD_CHANNEL` and the `ah health` additions, specified with
> [Local-State-Isolation.md](../Local-State-Isolation.md), were approved by
> the operator on 2026-10-25 ("OK, sounds good. I think I don't have
> objections to the other open items as well"). None of it exists yet.

## Local databases (`ah db ...`)

Maintenance of the build's own local databases: repairing a store whose
migration history this build does not recognize, and importing a database
from elsewhere (a file moved aside by hand, a quarantined original, another
channel's store). Neither command ever runs by itself. The one change AH makes
without a command is the automatic reset of a database of a retired lineage
([Local-State-Recovery.md § The lineage reset](../Local-State-Recovery.md#the-lineage-reset)),
which is announced and reported in `ah health`. The semantics
(classification, quarantine, import policies, merge rule) are defined in
[Local-State-Isolation.md](../Local-State-Isolation.md) and
[Local-State-Recovery.md](../Local-State-Recovery.md); this file defines the
terminal contract only. Status reporting stays in `ah health`.

Both commands act on the stores of the running build's channel (or on
`AH_HOME` / `AH_DAEMON_DB_PATH` when set). They refuse, with exit code 4, a
target store owned by another channel.

### ah db repair

```text
ah db repair [OPTIONS]

DESCRIPTION:
  Repair each selected store whose class is `unrecognized`, `unreadable` or
  `retired`: stop this channel's daemon (it is degraded while the store is
  unavailable), copy the store consistently, move the original and its
  -wal/-shm/-journal siblings into quarantine/, create the store afresh at
  the same path at this build's schema, and import every row this build can
  interpret from the copy. A store that is `current`, `behind` or `ahead` is
  left alone and reported, and the daemon is not stopped for it. The next
  command auto-spawns the daemon. Procedure: Local-State-Recovery.md § Repair.

OPTIONS:
  --store <daemon|state|all>   Store to repair (default: all).
  --dry-run                    Classify and print what would be done,
                               including the import counts read from a
                               staging copy; stop nothing, change nothing.
  --json                       Print the result as JSON (below).

EXIT CODES:
  0   Nothing to repair, or every selected store repaired with no row
      refused.
  1   Unexpected error (I/O, SQLite); the original is back in place or
      complete in quarantine, as the output says.
  2   Repaired, but at least one row was refused or a table was skipped;
      the details are in the output and in REASON.json.
  3   A store is held by another process (or the daemon did not stop);
      nothing was changed for it.
  4   A selected store is owned by another channel.
```

Output, one block per store, in the wording of
[Local-State-Messages.md § Repair report](../Local-State-Messages.md#repair-report)
followed by the per-table import table:

```text
daemon database  ~/.local/share/agent-harbor/daemon.sqlite
  class        unrecognized
  missing      20261028000100 (applied 2026-10-28T07:12:03Z by 0.7.3 (release, 2026-10-28, channel release))
  quarantine   ~/.local/share/agent-harbor/quarantine/20261029T081500Z-daemon.sqlite/
  table                       read  inserted  kept  refused
  sessions                    1243      1243     0        0
  account_limit_windows         88        88     0        0
  not imported: feedback_relay_v2 (unknown table), sessions.experimental_flag (unknown column)
state database   ~/.local/state/agent-harbor/state.db
  class        current (nothing to do)
```

`--json` prints `{"stores":[{"store","path","class","evidence":[{"version","kind","applied_by","applied_at"}],"action","quarantine","import":{"tables":[{"name","read","inserted","kept","refused","refusals":[{"reason","rows"}]}],"not_imported":[...]}}]}`;
`action` is one of `none`, `repaired`, `would_repair`, `held`, `refused`.

Repair has no `--stop-daemon` flag: it only acts on a store the daemon cannot
use, so stopping the daemon interrupts nothing that works. `ah db import`
keeps the flag, because its target is a working store.

### ah db import

```text
ah db import [OPTIONS] <FILE>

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
  (daemon.sqlite.bak-...), a quarantine directory's files (an original
  that a reset or repair already imported, after a fix to an import
  policy, or the post-flatten store set aside for a rollback), another
  channel's store.

OPTIONS:
  --store <daemon|state>       Target store. Default: inferred from the
                               source's identity stamp, else from its
                               tables; fails with exit code 1 and asks for
                               --store when both are possible.
  --wal <PATH>                 The source's write-ahead log, when it no
                               longer sits beside FILE as FILE-wal.
  --stop-daemon                Stop this channel's daemon before importing
                               and leave it stopped (the next command
                               auto-spawns it). Without it, a running daemon
                               makes the command exit with code 3 and the
                               PID it found: the target is a working store,
                               and stopping its daemon interrupts sessions.
  --dry-run                    Read the staging copy and print the counts;
                               write nothing.
  --json                       Same shape as `ah db repair --json`, one
                               store, `action` = `imported` or
                               `would_import`.

ARGUMENTS:
  FILE                         Path to the source database's main file.

EXIT CODES:
  0   Every row of every table with an import policy was imported or
      kept; none was refused.
  1   Unexpected error, or FILE is not a readable SQLite database.
  2   At least one row was refused (counted per table and reason;
      the other rows are imported).
  3   The target store is held by another process.
  4   The target store is owned by another channel, or is not usable
      (`unrecognized`, `unreadable`, or `retired` and not yet reset);
      repair it first.
```

The command warns, without failing, when FILE has no `-wal` sibling but its
header says it was in WAL mode (`ah: <FILE> was in WAL mode and has no -wal
beside it; rows written after its last checkpoint are not in it`).

EXAMPLES:

```bash
# A daemon database moved aside by hand, with its WAL still beside it
ah db import --stop-daemon ~/.local/share/agent-harbor/daemon.sqlite.bak-2026-10-24

# The WAL was left behind under the original name
ah db import --stop-daemon --store daemon --wal ~/.local/share/agent-harbor/daemon.sqlite-wal.old \
    ~/.local/share/agent-harbor/daemon.sqlite.moved

# Repair a store the banner reported, after looking at what would be imported
ah db repair --store daemon --dry-run
ah db repair --store daemon
```

### Environment

| Variable                       | Effect                                                                                                                                                                                                                                                                                                                                                                                        |
| ------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AH_SHARE_RELEASE_STATE=1`     | **New.** A dev-channel build uses the release state roots instead of its own (except the credential store), under the sharing rules of [Local-State-Channels.md § Sharing release state](../Local-State-Channels.md#sharing-release-state): it never creates, migrates, resets, repairs, imports into or re-stamps release databases. Ignored by release builds. Any other value is an error. |
| `AH_TEST_ISOLATION=1`          | **New.** Marks a test process (as does `NEXTEST_RUN_ID`, which cargo-nextest sets). Exported by the `just test-*` recipes, e2e harnesses and fixture tests. The state resolver refuses every default location and requires an explicit root ([Local-State-Channels.md § Test processes](../Local-State-Channels.md#test-processes)). Any other value than `1` is an error.                    |
| `AH_BUILD_CHANNEL`             | **New, build time only.** Read by the `ah-domain-types` build script: `release` (set by the `ah-release` Nix output and by the release workflows after their ancestry check against the release refs), `dev` (set by the default Nix outputs) or unset (`dev`); any other value fails the build. Never read at run time.                                                                      |
| `AH_HOME`, `AH_DAEMON_DB_PATH` | Unchanged in meaning and file names ([State-Persistence.md](../State-Persistence.md#db-locations)): `$AH_HOME/state.db`, `$AH_HOME/daemon.sqlite`. They win over the channel's roots, but are never an opt-in to sharing release state ([Local-State-Channels.md § Explicit overrides](../Local-State-Channels.md#explicit-overrides)).                                                       |

### Refusal banner

Every `ah` command prints, on stderr, before its own output, the
[refusal banner](../Local-State-Messages.md#refusal-banner) or the
[reset-deferred](../Local-State-Messages.md#reset-deferred) message for each
unavailable store of its channel, and the
[reset notice](../Local-State-Messages.md#reset-notice) once after a reset,
whatever the command and whether or not `--json` is given (stdout stays
machine-readable). `ah health` and the `ah db` commands report the same
content in their own output instead. A command that needs an unavailable store
then fails with exit code 1 and the banner's repair line.

### ah health: local state

`ah health` gains a **Local state** section with the content defined in
[Local-State-Messages.md § `ah health`](../Local-State-Messages.md#ah-health),
formatted like the other sections:

```text
Local state
  build            release, genesis 20261027000001 (retired: 20260921000001), daemon schema 20261027000400 (digest 9c1e…)
  daemon database  ~/.local/share/agent-harbor/daemon.sqlite  unrecognized  unavailable  error
                   missing from this build: 20261028000100; modified: 20261027000300
                   → ah db repair --store daemon
  state database   ~/.local/state/agent-harbor/state.db       current  read-write   ok
                   reset 2026-10-27 from retired genesis 20260921000001; original in ~/.local/state/agent-harbor/quarantine/20261027T081500Z-state.db/ (0 rows refused)
```

With `--json` the section is `local_state` as specified there.
