---
title: Local State Isolation and Coexistence
status: Draft
last_updated: 2026-10-25
---

# Local State Isolation and Coexistence

> **Status:** ☐ Planned. Milestones DBISO-M1 to DBISO-M11 in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> DBISO-AREQ1, DBISO-AREQ9, DBISO-AREQ14, DBISO-AREQ17, DBISO-AREQ18 and
> DBISO-AREQ19 quote the operator; where one of them goes beyond the quoted
> words, it says which part awaits confirmation. The other areqs are
> `[status:proposed]` until the operator confirms them. Related files:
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
3. **Migration discipline where releases come from.** Until `dev` is
   stabilised, releases are cut from `agents`, so a migration that a released
   `agents` commit contains is frozen there
   ([the freeze set](Database-Promotion-Gates.md#the-freeze-set); how much of
   `agents` that covers is [open question 2](#open-questions)). Afterwards
   the freeze is `dev`'s tip, and `dev`'s promotion gate runs upgrade and
   rollback tests against populated databases of earlier releases
   ([Database-Promotion-Gates.md](Database-Promotion-Gates.md)).

## Authoritative Requirements

### DBISO-AREQ1: A released build always opens its own state, whatever else ran on the machine

Operator requirement (2026-10-24), verbatim: "We need to find a solution that
would ensure that this never happens again in real releases of the product."

Stated as an outcome: a released build of AH is never left unable to open its
own local state because another build (a development, test or CI build, or an
older or newer release of the same [lineage](#lineages-and-flattens)) used
the same machine. A "released build" is a `release`-channel build
([Local-State-Channels.md § Build channels](Local-State-Channels.md#build-channels)): a packaged build of a commit on a
[release ref](Local-State-Channels.md#release-refs). During the interim of DBISO-AREQ19 that
includes release tags cut from `agents` and the `agents` commits fleets pin;
afterwards it is commits on `dev` and `stable`. Changed 2026-10-25 by the
operator's interim decision (DBISO-AREQ19). Rationale: the installed release
is what operators depend on; a developer trying a fix, a test run or a
rollback must not take it down. Observed: the end-to-end tests in DBISO-M9 run
each kind of other build against the same user account as a release build,
and the release build's daemon starts and serves its sessions afterwards in
every case.

### DBISO-AREQ9: A migration that reached `dev` is never rewritten

Operator requirement (2026-10-25), verbatim: "I think we can allow rewriting
migrations in agents, but if something reaches dev, it should not be
rewritten."

Stated as an outcome (wording pending operator confirmation): once a migration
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

Stated as an outcome (wording pending operator confirmation): a change reaches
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
silently start working with a different database?"). Pending operator
confirmation: the original and its `-wal`, `-shm` and `-journal` siblings
are kept unchanged in quarantine, and every row the build has an import
policy for is imported into the new database. Rationale: the operator chose a
lineage break over untangling the current histories; keeping and importing
the original means a break costs no session history. Observed: DBISO-M3's
classification test and DBISO-M9's pre-flatten reset test.

### DBISO-AREQ18: Database file names are unchanged (non-negotiable constraint)

Operator decision (2026-10-25), verbatim: "We can then keep the current DB
names."

`daemon.sqlite` and `state.db` keep their names at every location. Labelled a
non-negotiable constraint because it names the means. Rationale: with the
lineage reset (DBISO-AREQ17) a file-name break buys nothing, and the existing
names are what operators, scripts and backups know. Observed: the resolver
table test (DBISO-M2).

### DBISO-AREQ19: Until `dev` is stabilised, releases are cut from `agents` and fleets pin `agents`

Operator decision (2026-10-25), verbatim: "I think we need to keep pinning
agents until we manage to stabilize dev. We can also keep cutting releases
from agents until this happens."

The interim ends when the operator declares `dev` stabilised, after the
preconditions in [Local-State-Channels.md § Release refs](Local-State-Channels.md#release-refs) hold. Rationale: the
promotion to `dev` is blocked (the open promotion branch, pull request #658, was 798 commits behind
`agents`, with 32 failing checks, on 2026-10-25), and fleets cannot wait for it.
Observed: the release-ref list names `agents` until the exit is recorded
here, and the release workflow accepts a tag on `agents` (DBISO-M1).

## Proposed requirements `[status:proposed]`

The planning agent's decomposition of the operator's requirements, written
from the root-cause investigation of 2026-10-24 and the operator's reviews of
2026-10-25. They become authoritative once the operator confirms them.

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
refused before it can be released. Rationale: 277 ancestors of the 2026-10-24
pin produce fresh databases the pin refuses. Observed: a push to `agents`
during the interim, a release or fleet-pin tag, and a pull request into
`dev` that add a back-dated migration are refused (DBISO-M5).

### DBISO-AREQ11: A build embeds exactly the migration files in its source tree

A build's embedded migration set equals the set of migration files in the tree
it was built from, including files added since the previous incremental build,
and a build of a working tree with uncommitted changes is a `dev` build.
Rationale: stale embedded sets and never-committed working-tree migrations
were both observed. Observed: adding a migration file and rebuilding without
touching any Rust source changes the embedded set digest that `ah health`
reports.

### DBISO-AREQ12: Machines already affected get their session history back

A machine whose databases carry another lineage's migrations, or whose
operator moved a database aside by hand, reaches a working release with its
session history. A pre-flatten database is reset and imported automatically
(DBISO-AREQ17); a moved-aside database is importable on request, including the
data still in its `-wal` sibling. Rationale: fleet hosts are in this state
today. Observed: DBISO-M9's pre-flatten reset test, on a database with
dev-lineage migrations, and its recovery test, on a moved-aside database whose
newest sessions exist only in its `-wal` file.

### DBISO-AREQ13: Non-goal: compatibility guarantees for dev-channel state

Dev-channel state carries no forward or backward compatibility guarantee: a
migration rewritten outside the [freeze set](Database-Promotion-Gates.md#the-freeze-set)
(on a branch, or on `agents` where the freeze set allows it) can leave
such a database with a history the next build does not recognize. What AH
promises for it is detection, the loud refusal of DBISO-AREQ5 and the explicit
repair that imports the readable data. Dev-channel quarantines are bounded in
number. Rationale: DBISO-AREQ9 lets branches rewrite migrations. Observed:
DBISO-M9's dev rewrite test and the dev quarantine bound test (DBISO-M4).

### DBISO-AREQ15: Retired 2026-10-25 `[status:deprecated]`

Was "Upgrading to the first release with channel isolation keeps history and
leaves earlier files untouched". Retired when the operator kept the database
file names (DBISO-AREQ18) and chose a flatten with reset (DBISO-AREQ17): the
earlier files are now moved into quarantine and imported, not left in place.
The ID is not reused.

### DBISO-AREQ16: During the interim, no migration a released build contains is rewritten

While `agents` is a release ref (DBISO-AREQ19), a migration file contained in
a released `agents` commit (a release tag, or a commit a fleet pins) never
changes version, file name or normalized SQL and is never deleted, except by
a registered [flatten](Database-Promotion-Gates.md#the-flatten), and every
migration released after it has a higher version. Rationale: DBISO-AREQ9
lets `agents` rewrite migrations because nothing was released from it;
DBISO-AREQ19 releases from it, and a rewrite of a released migration locks
out the databases that applied it (the investigation found three renumbers
on `agents` that did exactly that). This areq takes back only as much of
DBISO-AREQ9's licence as that forces. Which `agents` migrations count as
released, every one at the tip or only those in a tagged release or fleet
pin, is an operator decision
([open question 2](#open-questions)). Observed: the range check refuses each
kind of rewrite of a frozen migration on push, on a release or fleet-pin
tag, and at promotion (DBISO-M5).

### DBISO-AREQ20: Non-goal: rollback across a flatten

A build that predates a flatten does not open a database that a build after
the flatten created or reset. It refuses it with its runner's error and writes
nothing; running pre- and post-flatten builds on one machine is unsupported.
The pre-flatten copy stays in quarantine, and restoring it by hand is
documented ([Local-State-Recovery.md § Rollback across a flatten](Local-State-Recovery.md#rollback-across-a-flatten)).
Rationale: making old builds understand a new genesis would need a change to
builds that already shipped. Observed: DBISO-M9's pre-flatten reset test runs
the pre-flatten binary afterwards and checks that it refuses without writing.

## Build channels and state roots

Serves: DBISO-AREQ1, DBISO-AREQ2, DBISO-AREQ3, DBISO-AREQ4, DBISO-AREQ11, DBISO-AREQ18, DBISO-AREQ19.

The build channels (`release`, `dev`), the checkout id, the
[release refs](Local-State-Channels.md#release-refs) with the interim and its
exit, test processes, the path table of every state root (the credential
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

Serves: DBISO-AREQ9, DBISO-AREQ10, DBISO-AREQ11, DBISO-AREQ14, DBISO-AREQ16.

The rules that release builds rely on (the freeze set, version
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
2. **Decision Needed (operator): the interim freeze set.** DBISO-AREQ9 lets
   `agents` rewrite migrations; DBISO-AREQ19 releases from `agents`;
   DBISO-AREQ16 freezes what was released. What counts as released decides
   how much of the licence survives the interim
   ([Database-Promotion-Gates.md § The freeze set](Database-Promotion-Gates.md#the-freeze-set)):
   - **A, the tip:** every migration at the tip of `origin/agents` is frozen.
     Any commit may be pinned untagged, and no migration on `agents` can be
     rewritten until the interim ends.
   - **B, released commits (recommended):** a migration is frozen once it is
     in a release tag (`v*`) or a fleet-pin tag (`fleet-pin/*`) on `agents`,
     and fleets pin only tagged commits. Migrations at the tip that no tag
     contains stay rewritable, and every fleet pin gets a CI check from the
     tag push, which no untagged pin can have. Its cost: a fleet pinned to an
     untagged commit is not protected; a later rewrite makes its databases
     `unrecognized`, refused loudly and repaired with `ah db repair`, never
     silently misread.

   The gates are specified for B; A is the same check with the target's tip
   as the freeze point.

3. **Resolved 2026-10-25 (operator): automatic reset.** A database of a
   retired lineage is reset automatically and loudly (DBISO-AREQ17); one of
   the current lineage that the build does not recognize is changed only by
   `ah db repair` (DBISO-AREQ5).
4. **Resolved 2026-10-25 (operator): names and numbers.** The database file
   names are kept (DBISO-AREQ18), and no migration is renamed or renumbered
   ("As long as we are flattening the migrations again, we can drop the
   rename idea"): `20260929000001`, back-dated below `dev`'s
   `20260930000001`, is folded into the new genesis.
5. **Resolved 2026-10-25 (operator): fleet pins and release tags** come from
   `agents` until the interim ends (DBISO-AREQ19). There are two channels:
   packaged builds of a release ref's commits made by the release workflow or
   the `ah-release` output are `release`, every other build is `dev`.
6. **Decision Needed: verifying Nix release builds.** A Nix build cannot
   check that its revision is on a release ref (or tagged, under option B of
   question 2), so `ah-release` relies on the pinner. Options: accept
   (proposed; the release and fleet-pin workflows check, the default output
   is `dev`, and a packaged dev build says so on every command); or publish
   signed release closures that fleets consume from a binary cache instead of
   evaluating the flake.
7. **Decision Needed: the promotion gate as a required check.** Proposed: add
   `migration-promotion-gate` to the required checks of `dev` and `stable` in
   branch protection ([Database-Promotion-Gates.md § Gates by branch](Database-Promotion-Gates.md#gates-by-branch)).
8. **Decision Needed: a restore command for rollback across a flatten.**
   Proposed: none; the manual procedure is documented (DBISO-AREQ20).

The fixture corpus has its own open questions in
[Database-Promotion-Gates.md § Open questions](Database-Promotion-Gates.md#open-questions).

## Implementation

Planned entry points (none exist yet):

- Channel and checkout id: `crates/ah-domain-types/build.rs`, `BUILD_CHANNEL`;
  the `ah-release` output and the channel arguments in
  [`nix/packages.nix`](../nix/packages.nix); `release-refs.toml`; the
  ancestry check in the release workflows.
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

Planned; listed with their milestones in the milestone file (DBISO-M9 holds
the end-to-end set, DBISO-M8 the fixture gate).
