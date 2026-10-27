---
title: Local State Store Identity, Classes and Unavailable Stores
status: Draft
last_updated: 2026-10-26
---

# Local State Store Identity, Classes and Unavailable Stores

> **Status:** ☐ Planned. Part of the DBISO initiative: the requirements and
> the lineages are in [Local-State-Isolation.md](Local-State-Isolation.md),
> the channels and roots in [Local-State-Channels.md](Local-State-Channels.md),
> the procedures in [Local-State-Recovery.md](Local-State-Recovery.md) and the
> wording in [Local-State-Messages.md](Local-State-Messages.md); the
> milestone is DBISO-M3 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).

## Store identity and classification

Serves: DBISO-AREQ5, DBISO-AREQ6, DBISO-AREQ8, DBISO-AREQ13, DBISO-AREQ17.

Each store created by a build that implements this spec carries a one-row
table, `ah_store_identity`, written in the same transaction as its genesis
migration:

| Column       | Meaning                                     |
| ------------ | ------------------------------------------- |
| `store`      | `daemon` or `state`                         |
| `channel`    | channel of the build that created it        |
| `checkout`   | checkout id, or empty for `release`         |
| `genesis`    | version of the genesis it was created under |
| `created_by` | full version string of the creating build   |
| `created_at` | RFC 3339 UTC                                |

The tracking table also records, per applied migration, the full version
string of the build that applied it (`applied_by`, a column pre-flatten
runners ignore), and `ah_store_imports` records every import into the store:
reason (`reset`, `repair`, `import`), source path, quarantine path, source
class and genesis, time, importing build, the source's size and modification
time (main file and `-wal`), whether the notice was shown, and the
[import result](Local-State-Recovery.md#import). These are runner tables: no
import policy copies them, and no consumer lists them as product markers. The
flatten and the stamp ship in the same release, so every database of the
current genesis has a stamp.

### Classes

On every open, under the store's migration lock, the runner classifies the
store against the build's embedded set and `LineagePolicy` before applying
anything:

| Class          | Condition                                                                                                                                                                                                                             |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `absent`       | no file at the store's location, or a file without any table                                                                                                                                                                          |
| `retired`      | a genesis row at a retired genesis version (any checksum, any later rows), or a retired runner marker, or an empty tracking table beside no product table ([§ Lineages and flattens](Local-State-Isolation.md#lineages-and-flattens)) |
| `current`      | current genesis; stamp matches the build (store, channel, checkout); every recorded row is embedded with the same checksum; nothing pending                                                                                           |
| `behind`       | as `current`, but some embedded migrations are pending                                                                                                                                                                                |
| `ahead`        | current genesis; stamp matches; every embedded migration is recorded with the same checksum; the extra rows all have versions above the build's newest                                                                                |
| `unrecognized` | current genesis with a missing, modified or back-dated row, no stamp, or a stamp of another store kind or checkout (or of another channel when the build is not sharing); or a lowest row that is no genesis this build knows         |
| `unreadable`   | not a SQLite database, fails `PRAGMA quick_check`, or the runner's own tables are malformed                                                                                                                                           |

The class, the evidence (the retired genesis, or each offending version tagged
`missing`, `modified`, `back-dated` or `newer genesis`, with its `applied_by`
and `applied_at` when known, and for `modified` the recorded row's
description and the embedded migration's) are one value (`StoreClassification`) that the
messages, the daemon's state report and `ah health` all print from.

### Behaviour by class

| Class          | Owner build                                                                                                                                                                   | Sharing build                |
| -------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `absent`       | [create it](Local-State-Recovery.md#creating-a-store)                                                                                                                         | unavailable                  |
| `retired`      | [reset it](Local-State-Recovery.md#the-lineage-reset) automatically, then open read-write; a dev build reaching an unstamped store through an override only on `ah db repair` | unavailable; nothing written |
| `current`      | open read-write                                                                                                                                                               | open read-write              |
| `behind`       | apply pending migrations, open read-write                                                                                                                                     | unavailable, sharing refusal |
| `ahead`        | open read-write without applying anything; report "written by a newer build"                                                                                                  | open read-write              |
| `unrecognized` | [unavailable](#unavailable-stores); nothing written; [`ah db repair`](Local-State-Recovery.md#repair)                                                                         | unavailable; nothing written |
| `unreadable`   | unavailable; nothing written; `ah db repair` salvages                                                                                                                         | unavailable                  |

`ahead` is safe to write for the release channel because release migrations
within a lineage are backward compatible: every promotion checks them against
the statement allow-list and runs the rollback test against the newest
releases ([Database-Promotion-Gates.md](Database-Promotion-Gates.md#rules)).
For the dev channel it carries no guarantee (DBISO-AREQ13); refusing it would
turn every rebuild of an older branch into an outage.

A dev build does not reset an unstamped `retired` store that an override led
it to, because that file may belong to release state and the dev build's
schema may include unreleased migrations; the store is unavailable with the
[reset-deferred](Local-State-Messages.md#reset-deferred) message until a
release build opens it or the operator runs `ah db repair`. A `retired` store
that is held by another process when the reset needs it is unavailable for
that run with the same message, and the reset is tried again on the next open.

## Unavailable stores

Serves: DBISO-AREQ5, DBISO-AREQ6, DBISO-AREQ7.

A store is **unavailable** to a process when its class is `unrecognized` or
`unreadable`, when it is `retired` and the reset cannot run now, or when the
process is sharing and would have to migrate it. Then:

- **Nothing is written.** The process does not migrate, stamp, checkpoint or
  rename the file. It reads only the tracking and identity tables, from a
  connection opened read-only (`mode=ro`) with checkpoint-on-close disabled.
- **Every command says so.** Every `ah` command prints the
  [refusal banner](Local-State-Messages.md#refusal-banner) on stderr, once,
  before its own output, for each unavailable store of its channel. It takes
  the state database's class from its own open and the daemon database's from
  the daemon handshake (or from its own read-only classification when no
  daemon answers). `ah health` and `ah db` print the same content in their own
  format instead.
- **The daemon starts.** Subsystems on an available store run normally. Each
  subsystem on an unavailable store reports itself unavailable in the
  daemon's state report, and every request that needs it fails with
  `StoreError::Unavailable { store, path, class }`, which the CLI prints with
  the banner's repair line. No subsystem serves empty data in place of an
  unavailable store.
- **Callers that swallow open failures today surface them.**
  `LaunchAccountAffinity::open` and the session registration in launch paths
  fail the launch with the error instead of logging a warning and continuing.
- **Account selection does not run blind.** A launch that would choose among
  several stored accounts while the daemon database is unavailable fails with
  the [account-selection refusal](Local-State-Messages.md#account-selection-refusal);
  naming the account (`--account`) skips the choice. The policy of
  [Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy)
  works with zero telemetry, but an unavailable store is not missing
  telemetry: it is a refused database with a one-command fix.
- **`ah health` reports `error`** for the store, with the same command.

**No read-only serving mode.** A build does not serve reads from a store it
does not recognize. The only foreign history that can be shown harmless to
read is a same-lineage store whose extra migrations were gated as backward
compatible, which is class `ahead` and read-write already. For any other,
nothing a build can inspect at run time establishes that its reads mean what
they meant: a data migration rewrites rows without changing the catalog, and
a trigger or a changed constraint is invisible to reads but not to the next
write. Reads of a refused store happen only inside import (from a staging
copy, through the import policies), which `ah db repair --dry-run` and
`ah db import --dry-run` expose for inspection.
