---
title: Local State Creation, Import and Repair
status: Draft
last_updated: 2026-10-25
---

# Local State Creation, Import and Repair

> **Status:** ☐ Planned. Part of the DBISO initiative: the requirements, build
> channels, state roots, store classes and messages are in
> [Local-State-Isolation.md](Local-State-Isolation.md); the milestone is
> DBISO-M4 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> The terminal contract of `ah state repair` and `ah state import` is in
> [CLI/state.md](CLI/state.md).

## Overview

A build creates its own store only when the store is `absent`, fills a new
store from older files by copy-import, and changes an existing store it does
not recognize only when the operator runs `ah state repair`. This file
specifies those three procedures and the first-run import that the first
epoch-2 release performs.

## Creating a store

Serves: DBISO-AREQ5, DBISO-AREQ15, DBISO-AREQ1.

A store is created only by an owner build that classified it `absent`, under
the store's migration lock (the `.migrate.lock` sibling of the store's path,
which already serializes concurrent creation):

1. Take the lock; classify again (another process may have created it
   meanwhile, and then the store is `current` and the steps end).
2. Create the database at a temporary name beside the final one, apply every
   embedded migration, write `ah_store_identity`.
3. If the store's [legacy file](Local-State-Isolation.md#database-files) exists, [import](#import)
   from it ([§ Rollout](#rollout-the-first-release-with-channel-isolation)).
   That is the release and integration channels at their default roots, and
   every channel under `AH_HOME`; a dev build at its own roots has no legacy
   file and starts empty.
   For epoch 3 and later: if the same root holds the store's file of a lower
   epoch, import from the newest one ([§ Schema epochs](Local-State-Isolation.md#schema-epochs)).
4. Rename the temporary database to the store's path, then release the lock.

The rename is the commit point: no process ever opens a half-created store,
and a process that waited on the lock finds a `current` one. A crash before
the rename leaves only the temporary file, which the next creation removes.

## Rollout: the first release with channel isolation

Serves: DBISO-AREQ15, DBISO-AREQ12, DBISO-AREQ1.

The first release that implements channel isolation is the first epoch-2 release. On
a machine that has run earlier builds:

- **Automatic copy-import, with a notice.** When the release store is
  `absent` and the legacy file exists, store creation imports from it (step 3
  above) into the store's one location; the legacy file stays an import
  source and is never used as the store. The [rollout notice](Local-State-Isolation.md#messages),
  naming both paths and the import counts, is shown once: by the CLI process
  that created the store, or, when the daemon created it, by the next CLI
  command, which receives it in the daemon handshake (the daemon then records
  it as shown in `ah_store_imports`). It is automatic because the alternative
  is worse in the way the operator objected to: an explicit import would have
  every upgraded installation start on an empty database, which is a release
  silently working with different data. The copy is safe to automate because
  it never writes the source.
- **The legacy files are never modified.** The import reads a copy (with the
  `-wal`), or uses the online backup API when another process holds the
  source ([§ Import](#import)). Afterwards the legacy files, `-wal` included,
  are byte-identical to what they were.
- **The legacy files stay in place.** A rollback to a release that predates
  channel isolation opens them and works, with the data as it was when the new release
  first ran: what the new release wrote since is not in them. A legacy file
  that pre-spec development binaries had already migrated stays unopenable by
  pre-spec releases, exactly as before channel isolation; the new release imports from
  it all the same, because import matches columns by name and does not need a
  recognized history.
- **Once, not repeatedly; reported when out of date.** The automatic
  import runs only when the store is `absent`. Writes the legacy file receives
  later (a pre-spec binary still in use) are not merged automatically, but
  they are not hidden either: the import records the size and modification
  time of the legacy main file and its `-wal`, and when either differs
  `ah health` reports `warn` ("the legacy file changed after the import")
  with the command that merges the new rows, `ah state import <legacy file>`,
  which is idempotent.
- **Integration builds do the same into the integration store**, so fleet
  hosts that pin `agents` keep their sessions. A host that later switches to
  release pins gets a release store imported from the legacy files, which do
  not contain what the integration builds wrote; `ah state import` of the
  integration store's file brings that over (see
  [open question 9](Local-State-Isolation.md#open-questions)).
- **An import with failures is still a created store.** A table that fails to
  import is rolled back alone and counted ([§ Import](#import)). The notice
  says how many tables failed, `ah health` reports `warn` while the newest
  import of the store has failures, and re-running the import after a fix
  merges in what is missing.

Because no build that implements channel isolation writes a legacy file, an unstamped
file is never presumed to belong to anyone: a legacy file is an import source,
and an unstamped file at a store's location is an
[unavailable](Local-State-Isolation.md#unavailable-stores) store.
Builds that predate channel isolation keep writing the legacy files whatever their
channel, and nothing a new build does can change that; from the first epoch-2
release on, they cannot reach any database a new build uses.

Databases that operators moved aside by hand (the 2026-10-24 fleet hosts did)
are recovered with `ah state import`, which reads the `-wal` as well
([CLI/state.md](CLI/state.md#ah-state-import)).

## Repair

Serves: DBISO-AREQ5, DBISO-AREQ12, DBISO-AREQ13.

Repair turns an `unrecognized`, `unreadable` or `unstamped` store of the
build's own channel back into a usable one at the same path. It runs only when
the operator runs [`ah state repair`](CLI/state.md#ah-state-repair); no build
repairs anything by itself. It refuses a store owned by another channel, and
an `unstamped` file named by `AH_DAEMON_DB_PATH`: that file may still be in
use by a build that predates channel isolation, so the operator points
`AH_DAEMON_DB_PATH` at a new file and copies from the old one with
`ah state import`. An `unstamped` file at any other store location carries an
epoch-2 file name, which no pre-spec build uses, so repairing it takes nothing
from anyone.

Every connection repair opens on the original sets
[`SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE`](https://www.sqlite.org/c3ref/c_dbconfig_defensive.html#sqlitedbconfignockptonclose)
before its first read. Without it, closing the last connection to a WAL
database checkpoints the `-wal` into the main file and deletes the `-wal`,
which would modify the original.

1. **No other user.** The command requires this channel's daemon to be
   stopped (`--stop-daemon` stops it). It takes the store's migration lock,
   opens the original without migrations, sets `locking_mode=EXCLUSIVE` and
   takes `BEGIN EXCLUSIVE`. If any other process holds the file, it changes
   nothing and exits with code 3, naming the holder when the PID file names
   it.
2. **Consistent copy.** `VACUUM INTO` a staging file in the quarantine
   directory, which folds the `-wal` contents in, then `PRAGMA
integrity_check` on the copy. For `unreadable`, salvage into the staging
   file with the SQLite [recovery API](https://www.sqlite.org/recovery.html)
   instead, and record what it could not recover.
3. **Move the original aside, whole.** Still holding the exclusive lock, and
   without checkpointing (the original stays byte for byte as found), rename
   the main file and every sibling that exists (`-wal`, `-shm`, `-journal`)
   into `quarantine/<UTC yyyymmddThhmmssZ>-<file name>/`
   ([§ Database files](Local-State-Isolation.md#database-files) gives the directory per platform),
   with a `REASON.json` (the `StoreClassification`, the repairing build, the
   staging file's name). The siblings move together or the step rolls back; a
   main file is never moved without its `-wal`. On Windows, where SQLite's open
   handles forbid renaming, the connection is closed first (still without a
   checkpoint) and the renames run under the migration lock alone; a process
   that opened the file in between makes a rename fail, the step rolls back,
   and the command exits with code 3.
4. **Rebuild at the same path.** [Create the store](#creating-a-store) afresh
   (migrated to the build's head, stamped), with the staging copy as the
   import source in place of the legacy file.
5. **Report.** Print the [repair report](Local-State-Isolation.md#messages) and the per-table import
   result, and store the result in `REASON.json` and `ah_store_imports`.

If any step fails, the original is put back (or, after step 3, left complete
in quarantine with the reason) and no new store is left at the path, so the
store stays unavailable and the message says where the original is.

Release and integration quarantines are never deleted by AH. For the dev
channel, a successful `ah state repair` of a store, as its last step, deletes
that store's quarantines beyond the newest five and lists them in its report
(DBISO-AREQ13); nothing else ever deletes one.

## Import

Serves: DBISO-AREQ5, DBISO-AREQ12, DBISO-AREQ15, DBISO-AREQ7.

Import copies the rows a build can interpret from a source database of any
lineage into a target store of the build's own schema. It is used by store
creation (legacy and lower-epoch files), by repair, and by `ah state import`.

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
  connection opened with checkpoint-on-close disabled, so the copy is
  consistent and the source unchanged.
- **Each table has a declared import policy** (`ImportPolicy` beside each
  store's schema in `ah-local-db`): its merge key (primary or natural key),
  the foreign keys to remap when the key is a local integer id, and whether
  it is imported at all (`skip` with a reason, e.g. derived caches that are
  rebuilt). A test fails when a table in the embedded schema has no policy.
- **Columns are matched by name.** The importer reads `PRAGMA table_info` of
  the source and copies only columns that exist in both, with the target's
  defaults for the rest. A source table or column the target does not know is
  counted, not guessed at.
- **Merge rule:** a row whose key is absent from the target is inserted; on a
  key present in both, the target row is kept and the conflict is counted. A
  repeated import of the same source therefore changes nothing.
- **One transaction per table**, so a table that fails (a constraint the
  source rows violate) is rolled back and reported, and the others still land.
- **Result:** per table, rows read, inserted, kept on conflict, failed; plus
  the source tables and columns not imported. It is printed and recorded in
  `ah_store_imports`.

## Implementation

Planned entry points (none exist yet): store creation, repair and import in
`crates/ah-local-db/src/state_repair.rs`, with an `ImportPolicy` beside each
store's schema; the `ah state` commands in `crates/ah-cli`.

## Key Integration Tests

Planned; listed in the milestone file under DBISO-M4 (procedures) and DBISO-M9
(rollout, recovery of a moved-aside database, repair end to end).
