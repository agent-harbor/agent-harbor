---
title: Local State Messages and Health Reporting
status: Draft
last_updated: 2026-10-26
---

# Local State Messages and Health Reporting

> **Status:** ☐ Planned. Part of the DBISO initiative
> ([Local-State-Isolation.md](Local-State-Isolation.md)); milestones DBISO-M2, DBISO-M3
> and DBISO-M6 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> The terminal formatting of the `ah health` section is in
> [CLI/db.md](CLI/db.md#ah-health-local-state).

## Messages

Serves: DBISO-AREQ6, DBISO-AREQ7, DBISO-AREQ3, DBISO-AREQ5, DBISO-AREQ17.

The wording below is normative up to the values. `<store>` is `daemon
database` or `state database`. Every message is printed from one
`StoreClassification` ([Local-State-Classes.md § Classes](Local-State-Classes.md#classes)).

### Refusal banner

Printed by every command, on stderr, for each unavailable store of its channel
whose class is `unrecognized` or `unreadable`:

```text
ah: error: the daemon database ~/.local/share/agent-harbor/daemon.sqlite has a migration history this build does not recognize; it is not used and nothing was written to it:
ah:   missing from this build: 20261028000100 (applied 2026-10-28T07:12:03Z by 0.7.3 (release, 2026-10-28, channel release))
ah:   modified: 20261027000300 (applied: session_prompt_snapshots; this build: imported_sessions_recording_generation)
ah:   back-dated: 20261027000200
ah: sessions, account selection and everything else that needs this database fail until it is repaired:
ah:   ah db repair --store daemon
ah: (the original will be kept in ~/.local/share/agent-harbor/quarantine/; add --dry-run to see what would be imported)
```

A `modified` line names, in parentheses, the migration the tracking row
records (its `description`) and the one this build embeds at that version,
each written as in its file name (`_` for the spaces the tracking table
stores). The two differ when two branches used one version for different
migrations. When they are the same (the file was edited after it was
applied), the parenthetical is `(session_prompt_snapshots, edited since it was
applied)`.

For `unreadable`, the first line says `is not a readable SQLite database`, and
the version lines are omitted. For a database of a newer genesis, the version
line is `created under genesis 20270301000001, newer than this build's
20261027000001: a newer build reset it; use that build (rollback across a
flatten is not supported)`, and the command lines are omitted.

### Reset notice

Printed once, by the CLI process that reset the store or, when the daemon did,
by the next CLI command:

```text
ah: the daemon database ~/.local/share/agent-harbor/daemon.sqlite was created under retired genesis 20260921000001 and has been reset to genesis 20261027000001
ah:   original kept unchanged in ~/.local/share/agent-harbor/quarantine/20261027T081500Z-daemon.sqlite/ (daemon.sqlite, daemon.sqlite-wal)
ah:   imported 1243 of 1243 sessions, 88 of 88 account-limit windows; 0 rows refused; 1 table not in this schema (see `ah health`)
ah:   builds older than genesis 20261027000001 cannot open the new database
```

When the genesis row's checksum is not one the build lists for that retired
genesis, the notice adds, after the first line,
`ah:   its genesis row has checksum 4be1f0c2a9d3…, not a known checksum of genesis 20260921000001 (a development build edited that file)`.
For a chain-era database, the first line names the retired runner marker
(`has the retired _sqlx_migrations tracking table`) instead of a genesis.

### Reset deferred

Printed by every command, like the banner, while a `retired` store cannot be
reset in this run:

```text
ah: the state database ~/.local/state/agent-harbor/state.db was created under retired genesis 20260921000001 and must be reset, but it is open in another process (PID 41822, ah 0.6.16); nothing was written to it
ah:   it is reset on the next open after that process exits; `ah daemon stop` also stops a daemon of an earlier build on these endpoints
```

The second line is `ah: a dev build does not reset a store it reached through
AH_HOME; run a release build, or: ah db repair --store state` for the override
case, and `ah: release state is never reset by another channel` for a sharing
build.

### Repair report

```text
ah: repaired the daemon database ~/.local/share/agent-harbor/daemon.sqlite:
ah:   kept the original in ~/.local/share/agent-harbor/quarantine/20261029T081500Z-daemon.sqlite/
ah:   imported 1243 of 1243 sessions, 88 of 88 account-limit windows; 2 tables not imported (see `ah health`)
```

### Sharing refusal

```text
ah: this dev build is using release state (AH_SHARE_RELEASE_STATE=1) and would have to migrate the daemon database ~/.local/share/agent-harbor/daemon.sqlite:
ah:   pending in this build: 20261028000200
ah: release state is never migrated by another channel; the daemon database is unavailable for this run
```

### Override refusal

Store owned by another channel, no opt-in:

```text
ah: AH_DAEMON_DB_PATH points this dev build at ~/.local/share/agent-harbor/daemon.sqlite, which the release channel owns; not opening it. Set AH_SHARE_RELEASE_STATE=1 to share it, or point AH_DAEMON_DB_PATH elsewhere
```

### Dev state notice

Printed on stderr by a dev build when the release channel's default location
of a store holds a database and the build is not under an explicit override
(`AH_HOME`, `AH_DAEMON_DB_PATH`) or in a test process. A build from a
workspace prints it once, when it creates its own store. A packaged dev build
(it is a Nix build that was started for no worktree; ☐ until the id is resolved
at start, every Nix build, whose id comes from a flake revision)
prints it on every command, and `ah health` reports `warn` for it, because a
packaged build beside release state is usually a host that should have been
given `ah-release`
([Local-State-Channels.md § Rollout order](Local-State-Channels.md#rollout-order)):

```text
ah: this is a dev build (channel dev, checkout 3f9c2a71b0de); it uses its own state in ~/.local/share/agent-harbor-dev/3f9c2a71b0de/ and does not use the release state in ~/.local/share/agent-harbor/
ah:   if this machine should run a release, install the ah-release package; the release state is untouched
```

### Account-selection refusal

```text
ah: error: not choosing among 4 stored claude accounts: the daemon database is unavailable (unrecognized migration history), so account-limit data is unknown
ah:   repair it: ah db repair --store daemon
ah:   or name the account: --account <name>
```

## `ah health`

Serves: DBISO-AREQ6, DBISO-AREQ11, DBISO-AREQ17.

`ah health` classifies each store from a read-only connection and never
creates, migrates, resets, repairs, imports into or stamps one. A **Local
state** section, one entry per store, plus the build:

- build channel, checkout id (dev), current genesis and retired geneses,
  embedded head version and set digest per migration root;
- per store: path, identity stamp, class, evidence (offending versions or the
  retired genesis), mode (`read-write`, `shared`, `unavailable`), for `ahead`
  the newest `applied_by`, and the newest import (reason, source, quarantine,
  time, counts, refused rows by table and reason, consumers still pending);
- status: `ok` for `current` and `ahead`, including after a reset whose import
  refused no row; `warn` while sharing, while a consumer's import is pending,
  when the newest import of the store refused rows, or for a packaged
  dev build beside release state ([dev state notice](#dev-state-notice));
  `error` for an
  unavailable store. The suggested action names the exact command
  (`ah db repair --store daemon`, `ah db import <path>`, `ah daemon stop`).

`ah health --json` carries the same as `local_state.build` and
`local_state.stores[]` with the field names above in snake case.
`local_state.build` has `channel`, `checkout_id` (dev builds only) and
`migration_roots[]`. Each entry of `migration_roots[]` has `crate`, `root`
(relative to the crate), `embedded_head_version`, `set_digest` (96 hex
digits, defined in
[Database-Promotion-Gates.md § Rules](Database-Promotion-Gates.md#rules),
rule 4) and `file_count`. The terminal shows the first 12 digits of the
digest. DBISO-M7 implements this build entry. The genesis fields and
`stores[]` are added by DBISO-M3 and DBISO-M6.
