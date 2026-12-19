---
title: Local State Creation, Reset, Repair and Import
status: Draft
last_updated: 2026-10-25
---

<!-- cspell:ignore autocheckpoint -->

# Local State Creation, Reset, Repair and Import

> **Status:** ☐ Planned. Part of the DBISO initiative: the requirements,
> lineages and store classes are in
> [Local-State-Isolation.md](Local-State-Isolation.md), the channels and state
> roots in [Local-State-Channels.md](Local-State-Channels.md); the message wording in
> [Local-State-Messages.md](Local-State-Messages.md); the milestones are
> DBISO-M4 and DBISO-M10 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> The terminal contract of `ah db repair` and `ah db import` is in
> [CLI/db.md](CLI/db.md).

## Overview

A build creates its own store only when the store is `absent`. It resets a
store of a [retired lineage](Local-State-Isolation.md#lineages-and-flattens)
by itself, keeping the original in quarantine and importing its rows. It
changes a store of the current lineage that it does not recognize only when
the operator runs `ah db repair`. All three end in the same two steps: a
fresh store created at the store's own path, and an import from a consistent
copy of the old one. This file specifies those procedures.

## Creating a store

Serves: DBISO-AREQ5, DBISO-AREQ1.

A store is created only by an owner build that classified it `absent`, or as
step 4 of the [move-aside procedure](#the-move-aside-procedure), under the
store's migration lock (the `.migrate.lock` sibling of the store's path, which
already serializes concurrent creation):

1. Take the lock; classify again (another process may have created it
   meanwhile, and then the store is `current` and the steps end).
2. Create the database at a temporary name beside the final one, apply every
   embedded migration, write `ah_store_identity`.
3. When called from the move-aside procedure, [import](#import) from its
   staging copy.
4. Rename the temporary database to the store's path, then release the lock.

The rename is the commit point: no process ever opens a half-created store,
and a process that waited on the lock finds a `current` one. A crash before
the rename leaves only the temporary file, which the next creation removes.

## The move-aside procedure

Serves: DBISO-AREQ5, DBISO-AREQ12, DBISO-AREQ17.

The [lineage reset](#the-lineage-reset) and [repair](#repair) both turn the
file at a store's path into a fresh store with the old rows, through these
steps. Every connection the procedure opens on the original sets
[`SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE`](https://www.sqlite.org/c3ref/c_dbconfig_defensive.html#sqlitedbconfignockptonclose)
before its first read; without it, closing the last connection to a WAL
database checkpoints the `-wal` into the main file and deletes the `-wal`,
which would modify the original.

1. **No other user.** Take the store's migration lock, open the original
   without migrations, set `wal_autocheckpoint=0` and
   [`locking_mode=EXCLUSIVE`](https://www.sqlite.org/pragma.html#pragma_locking_mode),
   then run an empty `BEGIN EXCLUSIVE; COMMIT`: in exclusive locking mode the
   connection keeps the exclusive lock after the transaction ends, until it
   closes, and the empty commit writes no WAL frame. If another process holds
   the file, change nothing and report it held, naming the holder when the
   PID file names it.
2. **Consistent copy.** `VACUUM INTO` a staging file in the quarantine
   directory (outside any transaction, as SQLite requires of `VACUUM`), which
   folds the `-wal` contents in, then `PRAGMA integrity_check` on the copy. For `unreadable`, salvage into the staging
   file with the SQLite [recovery API](https://www.sqlite.org/recovery.html)
   instead, and record what it could not recover.
3. **Move the original aside, whole.** Still holding the exclusive lock, and
   without checkpointing, rename the main file and every sibling that exists
   (`-wal`, `-shm`, `-journal`) into
   `quarantine/<UTC yyyymmddThhmmssZ>-<file name>/`
   ([Local-State-Channels.md § State roots](Local-State-Channels.md#state-roots)
   gives the directory per platform), with a `REASON.json` (the
   `StoreClassification`, the acting build, `reset` or `repair`, the staging
   file's name). The siblings move together or the step rolls back; a main
   file is never moved without its `-wal`. On Windows, where SQLite's open
   handles forbid renaming, the connection is closed first (still without a
   checkpoint) and the renames run under the migration lock alone; a process
   that opened the file in between makes a rename fail, the step rolls back,
   and the store is reported held.
4. **Rebuild at the same path.** [Create the store](#creating-a-store)
   afresh, migrated to the build's head and stamped, importing from the
   staging copy.
5. **Report.** Record the per-table import result in `REASON.json` and
   `ah_store_imports`, and print or deliver the report the caller names.

If any step fails, the original is put back (or, after step 3, left complete
in quarantine with the reason) and no new store is left at the path, so the
store stays unavailable and the message says where the original is.

Release quarantines are never deleted by AH. For the dev channel, a
successful move-aside, as its last step, deletes that store's quarantines
beyond the newest five and lists them in its report (DBISO-AREQ13); nothing
else ever deletes one.

## The lineage reset

Serves: DBISO-AREQ17, DBISO-AREQ5, DBISO-AREQ6, DBISO-AREQ21.

A store classified `retired`
([Local-State-Classes.md § Classes](Local-State-Classes.md#classes)) is
reset by the first owner build that opens it: the daemon for
`daemon.sqlite`, whichever of the daemon and a CLI process gets the migration
lock first for `state.db`. The reset is the move-aside procedure with
`reset` as its reason; it is not a substitute database in the sense of
DBISO-AREQ5, because it is triggered only by the database's own genesis row
or runner markers, it happens at the same path, and nothing of the original
is lost or hidden:

- **Imported automatically.** Step 4 imports every table that has an
  [import policy](#import). Tables of the retired lineage that the current
  schema no longer has, and columns it does not know, are counted, not
  guessed at; they stay readable in the quarantined copy.
- **Loud, in three places.** The acting process logs the reset at `warn`
  (store, path, retired genesis, quarantine directory, import counts). The
  [reset notice](Local-State-Messages.md#reset-notice) is printed once: by the
  CLI process that reset the store, or, when the daemon did, by the next CLI
  command, which receives it in the daemon handshake (the daemon then records
  it as shown in `ah_store_imports`). `ah health` reports the reset for as
  long as it is the store's newest import, with the path, the reason, the
  quarantine and the counts: `ok` when every row was imported or kept, `warn`
  when any row was refused.
- **Not now when it cannot be done safely.** When step 1 finds the file held
  (a pre-flatten process still running against it), or the build is sharing,
  or a dev build reached an unstamped store through an override, nothing is
  written, the store is unavailable for this run with the
  [reset-deferred](Local-State-Messages.md#reset-deferred) message, and the
  next open tries again. A release CLI first stops a pre-spec daemon on the
  release endpoints
  ([Local-State-Channels.md § Runtime endpoints](Local-State-Channels.md#runtime-endpoints-and-the-handshake)),
  which is the usual holder.
- **Once per lineage.** The new store is of the current genesis, so the reset
  never repeats for it. A pre-flatten build that later runs on the same
  machine refuses the new store and writes nothing (DBISO-AREQ20).

On a fleet host after the first post-flatten pin, the release roots hold the
databases that pre-spec `agents` pins wrote, often with dev-lineage
migrations mixed in. Both are `retired` (their genesis row is
`20260921000001`, whatever its checksum and whatever follows it), so the
first run resets and imports them, and no operator action is needed. Databases that operators moved aside by hand (the
2026-10-24 fleet hosts did) are recovered with `ah db import`, which reads the
`-wal` as well ([CLI/db.md](CLI/db.md#ah-db-import)).

PostgreSQL (the hosted backend of the same migration set) is reset by the
dedicated migration process only (`ah-migrate run --phase full-current`),
never by the runtime role, which refuses a `retired` database as it refuses a
legacy one today. Instead of `DROP DATABASE`, the migrator renames the
database to `<name>_retired_<yyyymmddThhmmssZ>` (after terminating its other
sessions, as the legacy path does) and creates a fresh one with the same
owner, encoding and locale. Importing a retired PostgreSQL database is not in
this initiative ([Database-Promotion-Gates.md § Open questions](Database-Promotion-Gates.md#open-questions)).

A database of a production deployment is never reset (DBISO-AREQ21). Every
hosted deployment declares its environment, `development` or `production`, in
the `ah-migrate` one-shot's environment as `AH_DEPLOYMENT_ENVIRONMENT`. The
variable is required and has no default: a missing or unknown value stops the
migrator before it connects. The migrator records the declared value in the
database (`ah_deployment_environment`, one row) on its first run against it,
and a database recorded as `production` stays production: a run that declares
`development` against it is refused. `ah-migrate run --phase full-current`
refuses to retire a database, or to drop one of the pre-genesis chain, when
the declared or the recorded environment is `production`. The refusal names
the database, the genesis it found and the environment, changes nothing, and
exits non-zero, so the serving release it gates does not start. No flag or
variable overrides it. A production database reaches each new schema by
forward migrations only
([Database-Promotion-Gates.md § The flatten](Database-Promotion-Gates.md#the-flatten)).

The local stores of a released build are production databases too, once a
production release of their lineage has shipped (DBISO-AREQ21). That release
lists the SQLite genesis in `production_geneses.toml`, no flatten can retire a
listed genesis, and so no later build classifies such a store `retired` or
resets it: it reaches each new schema by forward migrations only.

## Repair

Serves: DBISO-AREQ5, DBISO-AREQ12, DBISO-AREQ13.

Repair turns an `unrecognized`, `unreadable` or `retired` store of the build's
own channel back into a usable one at the same path. It runs only when the
operator runs [`ah db repair`](CLI/db.md#ah-db-repair), which stops this
channel's daemon first (the daemon is degraded while the store is
unavailable) and then runs the move-aside procedure with `repair` as its
reason, printing the [repair report](Local-State-Messages.md#repair-report).
It refuses a store owned by another channel. For a `retired` store it is the
lineage reset, run on request; that is how a dev build resets an unstamped
pre-flatten file it reached through an override.

## Rollback across a flatten

Serves: DBISO-AREQ20.

Unsupported: a pre-flatten build refuses a post-flatten store and writes
nothing. An operator who must run a pre-flatten build again restores its
database by hand: stop every AH process of the channel, move the current
`daemon.sqlite` or `state.db` and its siblings into a new quarantine
directory, and move the files of the quarantine the reset made back to the
store's path. The pre-flatten build then sees the data as it was at the
reset, without what post-flatten builds wrote since; the next post-flatten
build resets it again and imports it, and `ah db import` of the other
quarantine brings back what the post-flatten build had written.

## Import

Serves: DBISO-AREQ5, DBISO-AREQ12, DBISO-AREQ17, DBISO-AREQ7.

Import copies the rows a build can interpret from a source database of any
lineage into a target store of the build's own schema. It is used by the
move-aside procedure and by `ah db import`.

- **The source is never opened in place.** It is copied, with its `-wal`
  under the matching name, into a staging directory, and the copy is opened.
  The `-shm` is not copied: it is only an index of the `-wal`, and SQLite
  rebuilds it from the `-wal` when it is absent
  ([WAL format](https://www.sqlite.org/walformat.html)). SQLite then replays
  the WAL into the copy, so data that exists only in the `-wal` is imported
  and the original files are untouched. A `-wal` that no longer sits beside
  the main file can be named explicitly (`--wal`). A source that another
  process still holds open is copied with the
  [online backup API](https://www.sqlite.org/backup.html) from a read-only
  connection opened with checkpoint-on-close disabled. (The move-aside
  procedure already holds a consistent `VACUUM INTO` copy and imports from
  it directly.)
- **Each table has a declared import policy** (`ImportPolicy` beside each
  store's schema): its merge key (primary or natural key), the foreign keys to
  remap when the key is a local integer id, and whether it is imported at all
  (`skip` with a reason, e.g. derived caches that are rebuilt). A test fails
  when a table in the embedded schema has no policy.
- **Every consumer of a file imports its own tables.** `daemon.sqlite` also
  holds the `ah-notification-routing` tables, which that crate creates on its
  own first open. `ah-local-db` imports its tables in the move-aside
  procedure and records the staging copy in `ah_store_imports` as pending for
  the other consumers; `NotificationStore` imports its tables, under its own
  policies, the first time it opens the new store, and marks its part done.
  The reset notice and `ah health` report the import complete only when every
  consumer has.
- **Columns are matched by name.** The importer reads `PRAGMA table_info` of
  the source and copies only columns that exist in both, with the target's
  defaults for the rest. A source table or column the target does not know is
  counted, not guessed at.
- **Merge rule:** a row whose key is absent from the target is inserted; on a
  key present in both, the target row is kept and the conflict is counted. A
  repeated import of the same source therefore changes nothing.
- **Parents first, foreign keys enforced.** Tables are imported in the order
  of their foreign keys, a referenced table before the tables that reference
  it. A row whose remapped parent is not in the target is refused with that
  reason, so a refused row leaves no row of another table pointing at a row
  that is not there.
- **Per-row import.** An import runs in one transaction and inserts each
  table's rows one by one, parents first. A row the target refuses (a
  constraint, a type, a missing parent) is skipped and counted in the import
  result by table and reason; it never rolls back other rows, so a refused
  child row never holds back its parent's rows or its siblings. SQLite backs
  out only the failing statement and keeps the transaction open
  ([conflict resolution](https://www.sqlite.org/lang_conflict.html), `ABORT`).
  Foreign keys are checked as each row is inserted, never deferred to
  `COMMIT`, because a deferred violation fails the whole transaction there
  ([deferred foreign keys](https://www.sqlite.org/foreignkeys.html#fk_deferred)).
  The source database is kept unchanged in quarantine, so a refused row can
  be imported later by a build that accepts it.
- **Result:** per table, rows read, inserted, kept on conflict, refused (with
  the count per reason); plus the source tables and columns not imported. It
  is printed and recorded in `ah_store_imports`.

## Implementation

Planned entry points (none exist yet): store creation, the move-aside
procedure, reset, repair and import in
`crates/ah-local-db/src/state_repair.rs`, replacing
`recreate_legacy_sqlite_database` in
[`connection.rs`](../crates/ah-local-db/src/connection.rs) and
`delete_legacy_sqlite_database` /
`recreate_legacy_postgres_database` in
[`ah-db-migrations/src/legacy.rs`](../crates/ah-db-migrations/src/legacy.rs);
an `ImportPolicy` beside each store's schema and in
`ah-notification-routing`; the `ah db` commands in `crates/ah-cli`.

## Key Integration Tests

Planned; listed in the milestone file under DBISO-M4 (procedures) and DBISO-M9
(pre-flatten reset, recovery of a moved-aside database, repair end to end).
