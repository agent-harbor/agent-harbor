---
title: Local State Isolation and Coexistence
status: Draft
last_updated: 2026-10-25
---

# Local State Isolation and Coexistence

> **Status:** ☐ Planned. Milestones DBISO-M1 to DBISO-M11 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> DBISO-AREQ1, DBISO-AREQ9, DBISO-AREQ14, DBISO-AREQ17 and DBISO-AREQ21
> quote the operator. The others are the planning agent's decomposition, which the
> operator accepted on 2026-10-25 ("OK, sounds good. I think I don't have
> objections to the other open items as well"), together with the restated
> wording of DBISO-AREQ9, DBISO-AREQ14 and DBISO-AREQ17. The operator
> accepted them as a set, in that one message, not one by one. The planning
> agent reworded DBISO-AREQ10, DBISO-AREQ12 and DBISO-AREQ13 the same day to
> apply the operator's decisions (no interim freeze on `agents`; the fleet
> recovery moved from DBISO-AREQ12 into the plan). DBISO-AREQ15,
> DBISO-AREQ16, DBISO-AREQ18 and DBISO-AREQ19 are
> [retired](#retired-areqs). Related files:
> [Local-State-Channels.md](Local-State-Channels.md) (build channels, release
> refs, state roots, sharing),
> [Local-State-Recovery.md](Local-State-Recovery.md) (store creation, the
> lineage reset, repair, import), [Local-State-Classes.md](Local-State-Classes.md)
> (store identity, classes, unavailable stores),
> [Database-Promotion-Gates.md](Database-Promotion-Gates.md) (migration rules,
> the flatten, gates), [Local-State-Messages.md](Local-State-Messages.md)
> (message wording, `ah health`), [CLI/db.md](CLI/db.md) (terminal contract).
> The code this spec builds on was read on `agents` @ `5296e9b57` on
> 2026-10-24; branch and tag facts were checked on 2026-10-25.

## Overview

Every Agent Harbor (AH) build on a machine writes local state: the daemon
database, the CLI state database, key files, credentials, recordings, the
daemon's PID file and sockets. Each database carries a migration history that
the shared runner checks on every open
([Database-Migrations.md](../docs/Database-Migrations.md)). The runner refuses
a history it does not recognize, and that refusal is correct: the alternative
is running code against a schema it was not written for.

The refusal becomes an outage when one build writes another build's files. A
development build, a test, or a build of an unreleased commit can each record
migrations that a release does not embed, and from then on the release cannot
open its own state
([issue](../issues/2026-10-24-account-selection-runs-blind-when-the-daemon-database-cannot-be-opened.org)).

This spec makes that outcome impossible for a released build:

1. **Channels with their own state.** Each build has a _build channel_, fixed
   when it is built: `release` (a packaged build of a commit on a
   [release ref](Local-State-Channels.md#release-refs)) or `dev` (everything else). Each channel has
   exactly one location per database, and no build uses another channel's
   locations unless the operator asks. The database file names do not change.
2. **One flatten, then a frozen lineage.** All current migrations are folded
   into a new genesis migration. A database whose own tracking table says it
   was created under a retired genesis is reset automatically and loudly at
   the same path: the original is moved whole into quarantine and its rows
   are imported. A database of the current genesis whose history the build
   does not recognize is refused and repaired only on request.
3. **Migration discipline where releases come from.** A release ref outside
   the `dev` gates (`agents` during this campaign, per the
   [milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org))
   keeps its migrations rewritable: a rewrite that affects a released build
   ships with another flatten, so that build's databases are reset loudly and
   imported rather than refused
   ([Database-Promotion-Gates.md § Release refs outside the `dev` gates](Database-Promotion-Gates.md#release-refs-outside-the-dev-gates)).
   Migrations freeze at `dev`'s tip
   ([the freeze set](Database-Promotion-Gates.md#the-freeze-set)), and
   `dev`'s promotion gate runs upgrade and rollback tests against populated
   databases of earlier releases
   ([Database-Promotion-Gates.md](Database-Promotion-Gates.md)).

## Authoritative Requirements

DBISO-AREQ1, DBISO-AREQ9, DBISO-AREQ14 and DBISO-AREQ17 come first and quote
the operator; so does DBISO-AREQ21, which follows DBISO-AREQ20. DBISO-AREQ2 to DBISO-AREQ8, DBISO-AREQ10 to DBISO-AREQ13 and
DBISO-AREQ20 are the planning agent's decomposition of the operator's
requirements, written from the root-cause investigation of 2026-10-24 and the
operator's reviews of 2026-10-25, and accepted by the operator on 2026-10-25
(see the status note above).

### DBISO-AREQ1: A released build always opens its own state, whatever else ran on the machine

Operator requirement (2026-10-24), verbatim: "We need to find a solution that
would ensure that this never happens again in real releases of the product."

Stated as an outcome: a released build of AH is never left unable to open its
own local state because another build (a development, test or CI build, or an
older or newer release of the same [lineage](#lineages-and-flattens)) used
the same machine. A "released build" is a `release`-channel build
([Local-State-Channels.md § Build channels](Local-State-Channels.md#build-channels)): a packaged build of a commit on a
[release ref](Local-State-Channels.md#release-refs), including the release
tags and fleet pins made from such commits. Rationale: the installed release
is what operators depend on; a developer trying a fix, a test run or a
rollback must not take it down. Observed: the end-to-end tests in DBISO-M9 run
each kind of other build against the same user account as a release build,
and the release build's daemon starts and serves its sessions afterwards in
every case.

### DBISO-AREQ9: A migration that reached `dev` is never rewritten

Operator requirement (2026-10-25), verbatim: "I think we can allow rewriting
migrations in agents, but if something reaches dev, it should not be
rewritten."

Stated as an outcome (wording confirmed by the operator on 2026-10-25,
accepted recommendation): once a migration
file is in a commit on `dev`, its version, file name and normalized SQL never
change and it is never deleted, except by a [flatten](#lineages-and-flattens),
which retires the whole migration set at once and resets every database of it
(operator decision 2026-10-25, DBISO-AREQ17). Rationale: a flatten leaves no
database running on a changed history; a rewrite of one migration does.
Observed: the promotion gate refuses a pull request into `dev` that renames,
renumbers, deletes or non-comment-edits a migration present at `dev`'s tip
and is not a registered flatten, and no `SKIP` disables it (DBISO-M5).

### DBISO-AREQ14: Promotion to `dev` proves upgrade and rollback from populated databases of earlier releases

Operator requirement (2026-10-25), verbatim: "Since dev have hard gates while
agents should have minimal gates, the dev gates must also include realistic
upgrade and rollback tests from populated databases from previous versions."

Stated as an outcome (wording confirmed by the operator on 2026-10-25,
accepted recommendation): a change reaches
`dev` only after the release it would become has opened populated databases
written by earlier releases, upgraded them (in place within a lineage, by
reset and import across a flatten), and served all their importable data
through the product's own read paths, and after the earlier releases of the
same lineage have opened and used the databases it migrated. Rationale: "the
migrations apply" does not show that data survives, nor that a rollback works;
only real databases of real earlier releases show both. Observed: the fixture
tests ([Database-Promotion-Gates.md § Fixture tests](Database-Promotion-Gates.md#fixture-tests))
fail on a seeded data-losing migration, on a seeded backward-incompatible
migration and on a table without an import policy, and fail closed when the
fixture corpus is missing.

### DBISO-AREQ17: A database of a retired lineage is detected through its own records and reset, loudly, with its history kept

Operator requirement (2026-10-25), verbatim: "previously I've asked for some
kind of internal database mechanism to be used for detecting when the database
should be nuked? I'm happy to go through yet another migration flattening and
nuke cycle to resolve this mess."

Stated as an outcome: a build that opens a database whose own migration
records say it was created under a genesis the build lists as retired resets
it without being asked, at the same path, whatever migrations were recorded
on top of that genesis. The reset is never silent: it is logged, announced
once on the terminal, and recorded where `ah health` shows it, with the path
and the reason (this follows the operator's "Why would a release build
silently start working with a different database?"). Confirmed by the
operator on 2026-10-25 (accepted recommendation): the original and its `-wal`, `-shm` and `-journal` siblings
are kept unchanged in quarantine, and every row the build has an import
policy for is imported into the new database. Rationale: the operator chose a
lineage break over untangling the current histories; keeping and importing
the original means a break costs no session history. Observed: DBISO-M3's
classification test and DBISO-M9's pre-flatten reset test.

### DBISO-AREQ2: No build uses another channel's state by default

A build reads and writes none of another channel's state (any database,
credential, key file, recording, log, PID file, socket or lock) unless the
operator explicitly asks it to. This holds whatever the working directory,
and when the launching process strips AH's environment variables (as
`ah agent start` does). Rationale: every lockout observed so far began with a
non-release build opening the default paths. Observed: a dev build run from a
directory outside any checkout with `AH_HOME` and `AH_DAEMON_DB_PATH` unset
leaves every file under the release roots byte-identical (DBISO-M9).

### DBISO-AREQ3: Sharing release state from a dev build is explicit and cannot change the release schema

The operator can tell a dev build to use the release state (to test a fix
against real data). The opt-in is a single documented switch; pointing a path
override such as `AH_HOME` at release state is not an opt-in. While sharing,
the build applies no migration to, resets, repairs or re-stamps nothing in the
release databases. Rationale: sharing is sometimes necessary, but it must not
be able to recreate the lockout. Observed: a dev build with an unreleased
migration, run with the opt-in, does not open the release daemon database,
names the pending version, and the release build opens the database unchanged
afterwards.

### DBISO-AREQ4: Tests never fall back to a real home directory (non-negotiable constraint)

A test process that has not been given an explicit state location fails
loudly instead of resolving any default under the real home directory, for
every channel. Rationale: a test that opened the default daemon database
(fixed in `cf041c4e6`) is one of the recorded writers. Labelled a
non-negotiable constraint because the means (refuse, never default) is the
requirement. Observed: a test that clears its explicit root and opens the
default store gets a typed error, and no file appears under the real home.

### DBISO-AREQ5: A build never silently uses a different database, and never writes one whose history it does not recognize

Derived from the operator's review question of 2026-10-25: "Why would a
release build silently start working with a different database?" Each
database a build uses has exactly one location: the one its channel
defines, or the one an explicit override names. The build never puts another
database in its place: not one at another path, not one of another channel,
and not a rebuilt one, with one exception. The [lineage reset](#lineages-and-flattens)
of DBISO-AREQ17 is not a substitute: it is a planned, versioned break that the
database's own tracking table identifies, it happens at the same path, the
original is kept and imported, and it is reported loudly. A database of the
current genesis whose history the build does not
[recognize](Local-State-Classes.md#classes) is left byte for byte as found, not migrated and not
used. The build reports it on every command, the daemon starts with that
database marked unavailable, and every feature that needs it fails with an
error. Such a database is put right only by an explicit operator command,
which keeps the original in quarantine and imports every row the build can
read. A dev build that creates its own store while release state exists on
the machine says so, and a packaged dev build (a Nix build of the default
output) says so on every command (the
[dev state notice](Local-State-Messages.md#dev-state-notice)), so a machine
that should run a release and was given a dev build does not quietly start
without its history. Rationale: a release that quietly moved to another
database would hide data from the operator; one that wrote an unknown schema
could corrupt it. Observed: DBISO-M9's foreign-lineage test and its packaged
dev build test.

### DBISO-AREQ6: Every state problem names the store, the file, the versions and the fix

Any message about a database that is unavailable, was reset, was imported or
was repaired names the store (`daemon` or `state`), its absolute path, for a
migration mismatch each offending version with its kind, and the exact command
that resolves it. `ah health` reports the same for every store. Rationale: two
fleet incidents were diagnosed by guessing which of two databases had failed.
Observed: tests match the exact message lines of
[Local-State-Messages.md](Local-State-Messages.md) and the `ah health` JSON
fields.

### DBISO-AREQ7: An unusable daemon database never leads to blind account selection

When the daemon database is unavailable, a launch that would choose among
several stored accounts does not choose: it fails with an error that names the
database and the repair command, and says how to name an account explicitly.
A launch that names its account proceeds. Rationale: the 2026-10-24 fleet
matrix picked an account at its weekly limit because a database failure
removed all limit data without a word. Observed: with the daemon database
refused, a host-home launch over two stored accounts exits non-zero with that
error and starts no agent; the same launch with an explicit account starts.

### DBISO-AREQ8: Releases of one lineage roll back and forward on one machine

Rolling back to an earlier release of the same lineage, or running two such
releases side by side (a second install on `PATH`, a lagging executor image, a
Nix generation rollback), leaves both able to open their state, and each sees
the data the other wrote that its schema can represent. Rationale: the
2026-10-12 lockout was a newer build locking out an installed release.
Observed: DBISO-M8's fixture rollback test, part of every promotion to `dev`,
and DBISO-M9's end-to-end rollback test.

### DBISO-AREQ10: No migration ordering accident reaches a released build

A change whose migrations would make a database created by one released
commit unopenable by a later one (a version at or below a frozen one, a
duplicate version, a version collision between roots that share a store) is
refused before it reaches `dev` or `stable`. On a release ref outside the
`dev` gates, such a change ships with a flatten instead
([Database-Promotion-Gates.md § Release refs outside the `dev` gates](Database-Promotion-Gates.md#release-refs-outside-the-dev-gates)).
Rationale: 277 ancestors of the 2026-10-24 pin produce fresh databases the
pin refuses. Observed: a pull request into `dev` or `stable` that adds a
back-dated migration is refused, and the push hook warns about a push to a
release ref that adds one below a release tag's newest version without a
flatten (DBISO-M5).

### DBISO-AREQ11: A build embeds exactly the migration files in its source tree

A build's embedded migration set equals the set of migration files in the tree
it was built from, including files added since the previous incremental build,
and a build of a working tree with uncommitted changes is a `dev` build.
Rationale: stale embedded sets and never-committed working-tree migrations
were both observed. Observed: adding a migration file and rebuilding without
touching any Rust source changes the embedded set digest that `ah health`
reports.

### DBISO-AREQ12: A database moved aside by hand can be imported on request, with its `-wal`

A database that an operator moved aside by hand, together with its `-wal`
sibling if it has one, can be imported into the store it came from on
request, including the rows that exist only in the `-wal`. Rationale:
moving a database aside is the operator's first reaction to a store that
will not open, and the newest sessions of a live database are often still in
its `-wal`. A database of a retired lineage needs no request: DBISO-AREQ17
resets and imports it. Observed: DBISO-M9's recovery test, on a moved-aside
database whose newest sessions exist only in its `-wal` file.

### DBISO-AREQ13: Non-goal: compatibility guarantees for dev-channel state

Dev-channel state carries no forward or backward compatibility guarantee: a
migration rewritten outside the [freeze set](Database-Promotion-Gates.md#the-freeze-set)
(on a branch, or on `agents`) can leave
such a database with a history the next build does not recognize. What AH
promises for it is detection, the loud refusal of DBISO-AREQ5 and the explicit
repair that imports the readable data. Dev-channel quarantines are bounded in
number. Rationale: DBISO-AREQ9 lets branches rewrite migrations. Observed:
DBISO-M9's dev rewrite test and the dev quarantine bound test (DBISO-M4).

### DBISO-AREQ20: Non-goal: rollback across a flatten

A build that predates a flatten does not open a database that a build after
the flatten created or reset. It refuses it with its runner's error and writes
nothing; running pre- and post-flatten builds on one machine is unsupported.
The pre-flatten copy stays in quarantine, and restoring it by hand is
documented ([Local-State-Recovery.md § Rollback across a flatten](Local-State-Recovery.md#rollback-across-a-flatten)).
Rationale: making old builds understand a new genesis would need a change to
builds that already shipped. Observed: DBISO-M9's pre-flatten reset test runs
the pre-flatten binary afterwards and checks that it refuses without writing.

### DBISO-AREQ21: A production database is never flattened

Operator requirement (2026-11-30), verbatim: "schema flattens are acceptable
only during development. Once we reach production, the practice should be
outlawed."

Stated as an outcome: a production database keeps its lineage for as long as
it exists. It reaches every later schema through forward migrations, and no
build, tool, flag or variable resets it as `retired`. Two kinds of database
are production. A hosted deployment's database is production because the
deployment's configuration declares it so, not because of what the database
holds, and the database keeps that record. The local stores of a released
build (`daemon.sqlite`, `state.db`) are production once a production release
of their lineage has shipped, on every machine that runs one. The flatten of
DBISO-AREQ17 stays available only until the first production release of its
lineage ships. From then on the lineage's PostgreSQL and SQLite roots are both
listed in `production_geneses.toml`, and every store of that lineage, hosted
or on a user's machine, moves only by forward migrations. Rationale: a flatten
resets every database of the lineage it retires; a production database holds
live tenant data, and a released build's local stores hold the user's own
history, which a reset would leave only in a quarantined copy. Observed:
`ah-migrate` refuses to reset a database of a production deployment, with no
override; flatten registration refuses to retire a listed genesis; and the
commit a production release ships from lists the SQLite root's genesis
(DBISO-M10).

### Retired areqs

A retired areq keeps its heading, the title it had and the reason it was
retired, so its ID stays greppable; the ID is never reused.

#### DBISO-AREQ15: Retired 2026-10-25 `[status:deprecated]`

Was "Upgrading to the first release with channel isolation keeps history and
leaves earlier files untouched". Retired 2026-10-25, when the operator kept
the database file names (a campaign constraint, recorded in the
[milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org))
and chose a flatten with reset (DBISO-AREQ17): the earlier files are now
moved into quarantine and imported, not left in place.

#### DBISO-AREQ16: Retired 2026-10-25 `[status:deprecated]`

Was "During the interim, no migration a released build contains is
rewritten". Retired 2026-10-25, when the operator chose to keep flattening
instead of freezing `agents` ("OK, until we stabilize things onto dev, we'll
keep nuking the databases and flatted the migrations";
[open question 2](#open-questions)). Its steady-state part is DBISO-AREQ9;
while `agents` is a release ref, a rewrite that affects a released build
ships with a flatten and its databases are reset (DBISO-AREQ17), as
[Database-Promotion-Gates.md § Release refs outside the `dev` gates](Database-Promotion-Gates.md#release-refs-outside-the-dev-gates)
specifies.

#### DBISO-AREQ18: Retired 2026-10-25 `[status:deprecated]`

Was "Database file names are unchanged (non-negotiable constraint)". Retired
2026-10-25 on the operator's instruction ("AREQ18 is not a long-standing
requirements. It's a requirement for the current campaign, so it must be just
captured in a milestones plan"): keeping the current database file names
constrains this campaign, not the product, so the constraint moved to the
Introduction of the
[milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org).

#### DBISO-AREQ19: Retired 2026-10-25 `[status:deprecated]`

Was "Until `dev` is stabilised, releases are cut from `agents` and fleets pin
`agents`". Retired 2026-10-25, when the operator accepted the recommendation
to treat it as DBISO-AREQ18 ("OK, sounds good. I think I don't have
objections to the other open items as well"): an interim that ends when
`dev` is stabilised constrains this campaign, not the product, so the
constraint moved to the Introduction of the
[milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
The spec states the lasting behaviour: releases come only from commits on a
[release ref](Local-State-Channels.md#release-refs).

## Build channels and state roots

Serves: DBISO-AREQ1, DBISO-AREQ2, DBISO-AREQ3, DBISO-AREQ4, DBISO-AREQ11.

The build channels (`release`, `dev`), the checkout id, the
[release refs](Local-State-Channels.md#release-refs) and their phases, test
processes, the path table of every state root (the credential
store included), the quarantine directories, the daemon handshake, explicit
overrides and the `AH_SHARE_RELEASE_STATE` opt-in are specified in
[Local-State-Channels.md](Local-State-Channels.md).

## Lineages and flattens

Serves: DBISO-AREQ5, DBISO-AREQ8, DBISO-AREQ9, DBISO-AREQ17, DBISO-AREQ20.

A **lineage** is the migration set that begins with one genesis migration. A
**flatten** ends a lineage: it replaces every migration of a set with a new
genesis that creates the same schema, proven equivalent, and lists the old
genesis as **retired**. The rules for making one are in
[Database-Promotion-Gates.md § The flatten](Database-Promotion-Gates.md#the-flatten);
this section says how a build tells lineages apart.

**What is recorded.** Every database records its applied migrations in the
runner's tracking table `ah_schema_migrations`: version, description,
success, and the SHA-384 of the normalized SQL. The row with the lowest
version is the database's **genesis row**. Nothing else is needed to identify
the lineage, which is why the detection works on databases written by builds
that predate this spec. Builds that implement it also write the
[identity stamp](Local-State-Classes.md#store-identity-and-classification), which names the genesis
version.

**Which geneses a build recognizes.** Each consumer's `MigrationConfig`
gains a `LineagePolicy` (empty by default, so a consumer that never
flattened, such as `ah-billing` in the platform repository, is unaffected):

- the **current genesis**: the build's first embedded migration;
- the **retired geneses**: for each, its version and the checksums its
  genesis file is known to have had. For the flatten of `ah-local-db`
  decided on 2026-10-25 that is version `20260921000001`, with the
  normalized checksum of each backend's genesis file in every commit on
  `origin/agents` and the two raw-byte checksums of 2026-09-21
  (`GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21`). The version identifies the
  lineage; the checksums are evidence, reported with the reset, because a
  development branch may have edited the genesis file and its databases are
  still of the retired lineage. A flatten appends its predecessor; entries
  are never removed. `ah-local-db`'s `TransitionPolicy` entry, which concerns
  only the retired genesis, is dropped with it;
- the **retired runner markers** that already identify chain-era databases:
  SQLx's `_sqlx_migrations` tracking table, and all product marker tables
  (`sessions`, `tasks`) without any tracking table
  ([Database-Migrations.md § Legacy databases](../docs/Database-Migrations.md#legacy-databases)).
  These databases are now treated like retired-genesis ones: reset with
  quarantine and import, no longer deleted.

**How it is detected.** On every open, under the store's migration lock and
before planning anything, the runner reads the catalog and the genesis row.
The result is the store's class ([Local-State-Classes.md § Classes](Local-State-Classes.md#classes)): a genesis row at a
retired genesis version, whatever its checksum and whatever rows follow it,
or a retired runner marker, makes the store `retired`. A pre-flatten database
that also carries dev-lineage migrations, or failed (`success = false`) rows,
is therefore reset like any other; so is a tracking table with no rows beside
no product table (a creation that a pre-flatten runner interrupted after
creating the table). The current genesis row with its current checksum leads
to the ordinary history check. Anything else is `unrecognized`: a lowest row
that is neither a retired nor the current genesis, the current genesis
version with another checksum, a genesis row of a version newer than the
build's current genesis (a later flatten, see DBISO-AREQ20), and both
`_sqlx_migrations` and `ah_schema_migrations` present.

**What builds that predate a flatten see.** The new genesis is recorded in
the same `ah_schema_migrations` table, and no post-flatten database ever has
a `_sqlx_migrations` table. A pre-flatten runner therefore classifies a
post-flatten database as one of its own generation (it never deletes it as
legacy), plans, and refuses it before applying anything:
`migration <new genesis> was previously applied but is missing in the
resolved migrations`, behind the daemon's `could not open the daemon DB` or
`daemon failed to construct LocalTaskManager` prefix. A flatten must keep the
tracking table's name for this reason: under a new name, pre-flatten builds
would see product tables without their tracking table and delete the file.

**A future flatten** is the sanctioned way to resolve a lineage that cannot be
made consistent by new migrations, and the only way to make a change that is
not backward compatible ([Database-Promotion-Gates.md § Rules](Database-Promotion-Gates.md#rules)
rule 3). Each one costs every installation a reset and makes rollback across
it unsupported (DBISO-AREQ20), so it needs an operator decision recorded in
the flatten commit.

## Store identity, classes and unavailable stores

Serves: DBISO-AREQ5, DBISO-AREQ6, DBISO-AREQ7, DBISO-AREQ8, DBISO-AREQ13, DBISO-AREQ17.

The identity stamp, the import record, the store classes and what a build
does with each, and the rules for an unavailable store (nothing written, a
banner on every command, a degraded daemon, no blind account selection, no
read-only serving) are specified in
[Local-State-Classes.md](Local-State-Classes.md).

## Migration discipline

Serves: DBISO-AREQ9, DBISO-AREQ10, DBISO-AREQ11, DBISO-AREQ14.

The rules that release builds rely on (the freeze set, what replaces it on
`agents` while it is a release ref, version
order, backward compatibility within a lineage, exact embedding, the flatten
procedure) and the gates that enforce them, including the fixture corpus, are
specified in [Database-Promotion-Gates.md](Database-Promotion-Gates.md). The
contributor procedure is in
[Database-Migrations.md](../docs/Database-Migrations.md).

## Open questions

1. **Resolved 2026-10-25 (operator): the credential store** follows the
   general store, one per channel; channels share logins through the AH
   server's sync
   ([Local-State-Channels.md § State roots](Local-State-Channels.md#state-roots)).
2. **Resolved 2026-10-25 (operator): no interim freeze set.** The
   proposals were to freeze the whole `agents` tip, or the migrations of
   tagged `agents` releases. The operator chose neither: "OK, until we
   stabilize things onto dev, we'll keep nuking the databases and flatted the
   migrations". Migrations on `agents` stay rewritable until the exit; a
   rewrite that affects a released or fleet-pinned `agents` build ships with
   a flatten, and that build's databases go through the loud reset and
   import of DBISO-AREQ17
   ([Database-Promotion-Gates.md § Release refs outside the `dev` gates](Database-Promotion-Gates.md#release-refs-outside-the-dev-gates)).
   The freeze set is `dev`'s tip only (DBISO-AREQ9). DBISO-AREQ16 is
   retired, and fleets pin untagged `agents` commits.
3. **Resolved 2026-10-25 (operator): automatic reset.** A database of a
   retired lineage is reset automatically and loudly (DBISO-AREQ17); one of
   the current lineage that the build does not recognize is changed only by
   `ah db repair` (DBISO-AREQ5).
4. **Resolved 2026-10-25 (operator): names and numbers.** The database file
   names are kept (a constraint of this campaign, recorded in the
   [milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org)),
   and no migration is renamed or renumbered
   ("As long as we are flattening the migrations again, we can drop the
   rename idea"): `20260929000001`, back-dated below `dev`'s
   `20260930000001`, is folded into the new genesis.
5. **Resolved 2026-10-25 (operator): fleet pins and release tags** come from
   the release refs, which during this campaign include `agents` (the
   interim and its exit are in the
   [milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org)).
   There are two channels: packaged builds of a release ref's commits made
   by the release workflow or the `ah-release` output are `release`, every
   other build is `dev`.
6. **Resolved 2026-10-25 (operator, accepted recommendation): Nix release
   builds are trusted on the pinner's word.** A Nix build cannot check that
   its revision is on a release ref, so `ah-release` relies on the pinner;
   the release workflow checks its own builds, the default output is `dev`,
   and a packaged dev build says so on every command. Signed release
   closures from a binary cache are not pursued.
7. **Resolved 2026-10-25 (operator, accepted recommendation): the promotion
   gate is a required check.** `migration-promotion-gate` is a required
   status check of `dev` and `stable` in branch protection
   ([Database-Promotion-Gates.md § Gates by branch](Database-Promotion-Gates.md#gates-by-branch)).
8. **Resolved 2026-10-25 (operator, accepted recommendation): no restore
   command for rollback across a flatten.** The manual procedure is
   documented (DBISO-AREQ20).

The fixture corpus's questions are resolved in
[Database-Promotion-Gates.md § Open questions](Database-Promotion-Gates.md#open-questions).

## Implementation

Entry points. Implemented (DBISO-M1):

- Channel and checkout id: [`build.rs`](../crates/ah-domain-types/build.rs)
  and [`build_channel.rs`](../crates/ah-domain-types/src/build_channel.rs)
  (`BUILD_CHANNEL`, `CHECKOUT_ID`, `BuildIdentity`; the rules in
  `build_channel/inputs.rs`); the version string in
  [`ah-cli/src/version.rs`](../crates/ah-cli/src/version.rs); the PID file
  field and the handshake comparison in
  [`pidfile.rs`](../crates/ah-server/src/pidfile.rs) and
  [`client.rs`](../crates/ah-server/src/client.rs); the `ah-release` output
  and `devChannelEnv` in [`nix/packages.nix`](../nix/packages.nix);
  [`release-refs.toml`](../release-refs.toml) and
  [`check-release-ref-ancestry.sh`](../scripts/check-release-ref-ancestry.sh),
  run by `release.yml`'s `release-ref-check` job and by `publish-release.yml`.

Planned (none exist yet):

- One resolver: `ah_domain_types::state_layout`, behind the resolvers that
  exist today: `ah_domain_types::ah_state_base_dir`,
  `Database::default_daemon_path` and `daemon_data_dir` in
  [`connection.rs`](../crates/ah-local-db/src/connection.rs), the PID file and
  control socket in [`ah-server/src/paths.rs`](../crates/ah-server/src/paths.rs),
  `socket_dir` and `task_manager_socket_path` in
  [`task_manager_wire.rs`](../crates/ah-core/src/task_manager_wire.rs),
  `default_uds_path` in [`ah-acp-bridge`](../crates/ah-acp-bridge/src/lib.rs),
  `ah_managed_state_root` in
  [`agent/start.rs`](../crates/ah-cli/src/agent/start.rs),
  `DEFAULT_REST_PORT` in
  [`daemon/serve.rs`](../crates/ah-cli/src/daemon/serve.rs), the credential
  store root, and the two enumerations
  [`agent_harbor_state.rs`](../crates/ah-domain-types/src/agent_harbor_state.rs)
  and [`ah_core::state_roots`](../crates/ah-core/src/state_roots.rs).
- Lineage detection, classification, stamp, `applied_by`, `ah_store_imports`:
  `crates/ah-db-migrations` (`config.rs`: `LineagePolicy` beside
  `TransitionPolicy` in `MigrationConfig`; `plan.rs`, `runner.rs`;
  `legacy.rs`, whose deletion
  helpers give way to the reset); the policy data in
  [`ah-local-db/src/migrations.rs`](../crates/ah-local-db/src/migrations.rs).
- Store creation, reset, repair and import:
  `crates/ah-local-db/src/state_repair.rs`, replacing
  `recreate_legacy_sqlite_database` in `connection.rs`; `ImportPolicy`
  beside each store's schema.
- Unavailable stores: `StoreError::Unavailable` in `ah-local-db`; the launch
  paths in `crates/ah-cli/src/agent/session_affinity.rs` and
  `credential_selection.rs`.

## Key Integration Tests

- [`build_channel.rs`](../crates/ah-domain-types/tests/build_channel.rs): a build without `AH_BUILD_CHANNEL` is `dev` with its checkout id, and the build script refuses any other value (DBISO-M1).
- [`release_channel_ancestry_contract.py`](../tests/release_channel_ancestry_contract.py): `release.yml` builds the release channel only after the ancestry and clean-checkout check (DBISO-M1); the check job first removes submodule worktrees a reused persistent-runner workspace kept from an earlier job (`scripts/deinit-unrequested-submodules.sh`), so the clean-checkout verdict does not depend on the previous job, while a modified file or a moved submodule pin still fails.
- [`nix-package-channel-test`](../tests/nix-package-channel-test) (`just test-nix-package-channel`): the Nix outputs' channels (`ah`, `agent-harbor` and `agent-harbor-macos-app` and their `-release` counterparts) and the dirty-tree refusal of the release outputs (DBISO-M1).

The rest are planned; listed with their milestones in the milestone file (DBISO-M9 holds
the end-to-end set, DBISO-M8 the fixture gate).
