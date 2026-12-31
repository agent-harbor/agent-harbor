---
title: Database Migration Rules, the Flatten and Promotion Gates
status: Draft
last_updated: 2026-10-27
---

# Database Migration Rules, the Flatten and Promotion Gates

> **Status:** ◐ Partly implemented: the exact embedding (DBISO-M7) and the
> hooks, flatten registration and range check (DBISO-M5); the fixture tests
> and the flatten itself are planned. Part of the DBISO initiative: the requirements are in
> [Local-State-Isolation.md](Local-State-Isolation.md#requirements),
> the milestones (DBISO-M5, DBISO-M7, DBISO-M8, DBISO-M10) in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> The contributor procedure is in
> [Database-Migrations.md](../docs/Database-Migrations.md).

## Overview

Release builds come only from commits on the
[release refs](Local-State-Channels.md#release-refs). A migration stops
being changeable once it is in the [freeze set](#the-freeze-set), the
migrations at the tip of `origin/dev`. Outside it, on branches and on
`agents`, migrations change freely. While `agents` is a
[release ref](Local-State-Channels.md#release-refs), a rewrite there that would strand the databases of a released
`agents` build ships with a [flatten](#the-flatten), which resets them loudly
(DBISO-REQ17), instead of being refused ([§ Release refs outside the `dev`
gates](#release-refs-outside-the-dev-gates)). `agents` has no CI, by the
branching policy of the Metacraft development guidelines ("`agents` Has No CI:
Local Gates Only"), so its gates are local hooks. The hard gates run on every
pull request into `dev`: tree checks, and tests that run the candidate release
against populated databases written by earlier releases and run earlier
releases against databases the candidate migrated. The one sanctioned way to
rewrite a frozen migration is a flatten.

## Rules

Serves: DBISO-REQ9, DBISO-REQ10, DBISO-REQ11, DBISO-REQ8, DBISO-REQ14.

1. **Frozen in the freeze set.** A migration file in the
   [freeze set](#the-freeze-set) never changes version, name or normalized
   SQL, and is never deleted, except by a registered flatten. Migrations reach `stable`
   only through `dev`: every migration file in the head of a pull request into
   `stable` must already be on `dev`'s tip, identical in normalized SQL, so a
   hotfix that needs a migration lands on `dev` first. Outside the freeze set
   a migration may be renumbered, edited, squashed or deleted; the databases
   that applied the earlier form are dev stores, which
   [refuse it and are repaired](Local-State-Recovery.md#repair)
   (DBISO-REQ13).
2. **Landing order is version order.** Every migration a pull request into
   `dev` or `stable` adds has a version above every version of its migration
   root in the freeze set, and no version repeats
   across roots that share a store. Rationale for a landing-time check over a
   runner that tolerates out-of-order migrations: a tolerant runner applies
   the same set in different orders on different machines, so the schema
   depends on history and correctness depends on every pair of migrations
   commuting, which no check can establish for data migrations. There is no
   out-of-order allow-list. A back-dated migration on a branch is renumbered
   before it lands.
3. **Backward compatible within a lineage.** A migration that enters the
   freeze set may only add tables, add columns that are nullable or have a default,
   add indexes on new tables or non-unique indexes on existing ones, add views
   and triggers that do not reject writes valid under the previous schema,
   insert seed rows, and backfill a column it adds: an `UPDATE` that sets only
   columns added by the same migration (operator, 2026-10-26). Anything else
   needs a flatten, which a root whose genesis runs in production cannot have
   (DBISO-REQ21). The check is a statement
   allow-list over the normalized SQL; a trigger body containing `RAISE` is
   outside the list. The allow-list is necessary, not sufficient: a data
   rewrite expressed with allowed statements is caught by the
   [fixture tests](#fixture-tests).
4. **Exact embedding.** `ah-local-db` (and every other crate that embeds
   migrations with `sqlx::migrate!`) has a `build.rs` that emits
   `cargo:rerun-if-changed=<migration root>` for each root (Cargo rescans a
   directory for any change, additions included) and compiles in a SHA-384
   digest of the sorted `(path, normalized checksum)` list. `ah health` prints
   the head version and digest; a test compares the digest with the tree.

   The digest is computed per migration root. The list has one entry per file
   that `sqlx::migrate!` embeds from the root: a regular file (symbolic links
   followed) directly in the root, not in a subdirectory, whose name splits at
   its first `_` into an integer version and a rest ending in `.sql`. Up and
   down files are separate entries. An entry's path is relative to the
   crate's manifest directory and uses `/` separators, for example
   `migrations/postgres/20260921000001_genesis.up.sql`. Its checksum is the
   normalized checksum that the runner records. The digest is the SHA-384 of
   the UTF-8 text with one line per entry, sorted by path in byte order: the
   checksum as 96 lowercase hex digits, two spaces, the path and `\n`. This is the
   `sha384sum` line format of the pin manifests, with crate-relative paths so
   that the digest does not depend on where the source sits. An empty root
   has the SHA-384 of the empty text. Because the checksums are normalized, a
   comment-only edit leaves the digest unchanged. The head version is the
   highest version in the list. The definition and the shared build-script
   code are in `crates/ah-db-migrations/src/embedded_set.rs` and
   `build_script.rs`. The `migrate!`-embedding crates are `ah-local-db`
   (roots `migrations` and `migrations/postgres`), and `ah-billing` and
   `ah-breakage-ingest` in the platform repository. `ah-notification-routing`
   embeds its files one `include_str!` at a time. It has the same `build.rs`,
   and its test also requires the embedded list to equal the tree.

5. **Release builds come from the release refs.** The `release` channel is
   set only by `release.yml`'s build jobs after its ancestry and
   clean-checkout check against `release-refs.toml`, and by the `ah-release`
   Nix output, which refuses a dirty tree; `publish-release.yml` publishes
   only a run whose commit passes the same check. The one exception is the
   gate's own candidate build, which is never published.
6. **Upgrade and rollback are proven at promotion to `dev`** by the fixture
   tests. Releases cut from `agents`, while it is a release ref, are
   proven by neither; what keeps their databases usable is the flatten and
   reset of [§ Release refs outside the `dev` gates](#release-refs-outside-the-dev-gates).

## The freeze set

Serves: DBISO-REQ9, DBISO-REQ10, DBISO-REQ1.

The **freeze set** is the set of migration files at the tip of `origin/dev`
(DBISO-REQ9): the migrations every `dev` and `stable` release may have
applied, and so the set no change may rewrite (rule 1). It is the same
whichever refs `release-refs.toml` lists; no setting changes it.

### Release refs outside the `dev` gates

While `release-refs.toml` lists `agents` (during this campaign, per the
[milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org)),
builds released from it reach
fleets without passing the `dev` gates, and `agents` has no freeze set:
its migrations may be renumbered, edited or deleted as on any branch. A
change that would leave the databases of a released or fleet-pinned `agents`
build with a history later builds do not recognize (it renumbers, edits or
deletes a migration that build contains, or adds one below that build's
newest version) ships with a registered [flatten](#the-flatten) in the same
push. The flatten bumps the genesis, so those databases are classified
`retired` and reset loudly, with quarantine and import (DBISO-REQ17), rather
than refused. A rewrite that touches only migrations no released build
contains needs nothing. If a change that strands a released build ships
without a flatten, its databases are `unrecognized`: refused loudly (DBISO-REQ5), never
silently misread. Each host then repairs them with `ah db repair`, or a
flatten pushed afterwards retires their genesis so that the next build
resets them as `retired`. A flatten needs the
lineage reset in the builds it ships in, so until the reset is on `agents`
([rollout order](Local-State-Channels.md#rollout-order) step 4) a rewrite
that affects a released build cannot ship with a flatten: it waits for, or
joins, the push that brings the first one ([§ The flatten](#the-flatten),
order of landing). The operator chose this on 2026-10-25
("OK, until we stabilize things onto dev, we'll keep nuking the databases and
flatted the migrations"); how the current campaign applies it is in the
[milestone plan](../milestones/2026-10-24-Local-State-Isolation.milestones.org).

The **release-tag check** is the one local aid: `check-migrations-append-only.py
--release-tags <ref>` lists every release tag (`v*`) that is an ancestor of
the ref and holds the ref's genesis file, and reports each migration of such
a tag that the pushed tree renumbers, edits beyond comments or deletes, and
each added migration whose version is below a tag's newest, unless the tree is
a registered flatten. The `pre-push` hook runs it for pushes to a release ref
and warns; it never blocks the push. It cannot see a fleet pin of an untagged
commit; whoever rewrites such a commit's migrations checks the fleet pins
themselves.

A tag holds the ref's genesis file when its tree has the path of the ref's
genesis migration (the lowest version) in each flattened root; a tag of a
retired genesis does not, so it is never compared. The hook is
`migrations-release-tags` in `.pre-commit-config.yaml` (`--pre-push` mode).
It takes the pushed commit and the remote's current value of the ref from
git's `pre-push` input (through prek's `PRE_COMMIT_*` variables, or from
stdin when git runs the script directly), fetches the remote's `v*` tags and
the pushed branch into `refs/ah-migration-hooks/<remote>/` (never over local
tags or remote-tracking branches), and compares every tag reachable from
either commit, so a force push that drops a tagged commit is still checked.
When the fetch fails it falls back to the local tags and says so.

## Gates by branch

Serves: DBISO-REQ9, DBISO-REQ10, DBISO-REQ14.

| Where                                                            | What it checks                                                                                                                                                                                                                                                                                       | Effect                                                                                 |
| ---------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| `pre-commit` hook `migrations-append-only` (local, every branch) | Static only, no network: file naming and up/down pairing; no duplicate version in the tree; both backends paired; a file in the locally known freeze set is unchanged in normalized SQL unless the change is a registered flatten; warns when an added version is not above the freeze set's maximum | Blocks the commit; `SKIP` is honoured, as for every local hook                         |
| `pre-push` hook (local, pushes to a ref in `release-refs.toml`)  | The [release-tag check](#release-refs-outside-the-dev-gates) against the remote: git passes the hook the remote's current value of each ref, and the hook fetches the remote's tags, so stale local refs do not matter                                                                               | Warns; never blocks the push                                                           |
| Pull request into `dev`, and its merge queue (CI, required)      | The [range check](#the-range-check) against `dev`'s tip; the [fixture tests](#fixture-tests); the embedded-digest test                                                                                                                                                                               | Blocks the merge; the job does not read `SKIP`                                         |
| Pull request into `stable` (CI, required)                        | The range check against `stable`'s tip; every migration file at the head is on `dev`'s tip, identical (rule 1); the fixture upgrade test                                                                                                                                                             | Blocks the merge; the job does not read `SKIP`                                         |
| Release workflows (`release.yml`, `publish-release.yml`)         | The commit is an ancestor of a release ref and `release.yml`'s checkout is clean                                                                                                                                                                                                                     | `release.yml`: no `release`-channel build; `publish-release.yml`: nothing is published |

The commit hook's **locally known freeze set** is `origin/dev` as last
fetched (`--freeze-ref` overrides it); in a clone without that ref it makes
the static checks only. Its warning covers the migrations the commit adds,
so a back-dated migration already on the branch is not repeated on every
later commit.

The two pull request gates are one job, `migration-promotion-gate`, in its own
workflow, `.github/workflows/migration-promotion-gate.yml`, triggered by
`pull_request` into `dev` and `stable` and by `merge_group`. It is not part of
`ci.yml`, whose `pull_request` trigger covers only `dev`. Like every workflow
here it has no trigger on pushes to `agents`, which
`tests/agents_branch_ci_contract.py` pins; `release.yml` triggers on tags.

Nothing refuses a migration change on `agents`: its freeze set is empty, and
the push hook only warns. Released `agents` builds are protected by the
flatten that ships with a rewrite affecting them
([§ Release refs outside the `dev` gates](#release-refs-outside-the-dev-gates)).

### The range check

`scripts/hooks/check-migrations-append-only.py --range <base>..<head> --target
<ref>` compares trees, not a staged diff. The target's **frozen tree** is the
target tip's tree (`dev` or `stable`). `<head>` is the commit checked: in CI
the pull request's merge commit or the merge-queue head. Every endpoint must
resolve, or the check fails closed (exit 2); `<base>` is only resolved, since
the comparison is between `<head>` and the target tip. The gate into `stable`
adds `--require-in origin/dev`, which requires every migration file at
`<head>` to be on `dev`'s tip, identical in normalized SQL (rule 1). The release-tag check reuses the same
comparison with the tree of each qualifying release tag in its place, and
reports instead of refusing:

- Files present in the frozen tree must be present and byte-identical in
  normalized SQL at `<head>` (rule 1), and so must their lines in the
  checksum manifest
  (`crates/ah-local-db/tests/fixtures/migration_checksums.sha384`);
  recomputing the manifest in the same change does not help. The one
  exception is a [registered flatten](#the-flatten);
- files at `<head>` that the frozen tree lacks are checked against the freeze
  set's maximum version per root, for duplicates across roots sharing a
  store, against their own manifest lines, and against the statement
  allow-list (rules 2 and 3);
- the check runs on the tree a merge produces, so a merge commit that
  combines two already-checked parents is evaluated on its result, without
  the false positive of a per-commit diff.

The **statement allow-list** (rule 3) works statement by statement on the
normalized SQL of each added migration that applies (an `.up.sql`, or a
notification-routing file; never a `.down.sql`), in version order. The
frozen schema is that of the whole store: what the target tip's migrations of
every root sharing the database create or rename into being. It
accepts `CREATE TABLE` of a table the frozen schema lacks; `ALTER TABLE ...
ADD COLUMN` on an existing table, when the column is nullable or has a
default and is neither `PRIMARY KEY` nor `UNIQUE`; `CREATE INDEX`, and
`CREATE UNIQUE INDEX` on a new table; `CREATE VIEW` (not `OR REPLACE` of an
existing view); `CREATE TRIGGER` whose body has no `RAISE` and, on
PostgreSQL, whose function the added migrations create without `RAISE`;
`CREATE FUNCTION` of a new function; and `INSERT` that rewrites no row (not
`INSERT OR REPLACE` or `ON CONFLICT ... DO UPDATE`); and the backfill of
rule 3, an `UPDATE` of an existing table whose `SET` assigns only columns
that the same migration file adds to it with `ADD COLUMN` (an earlier
release never reads or writes them). An object the added
migrations create is new: every statement on it is accepted, including a
rename (its new name stays new) and its drop, because no earlier release
knows it. Everything else (`DROP`, `DELETE` of existing data, any other
`UPDATE` of it,
`ALTER TABLE` other than adding a column, `PRAGMA`, PostgreSQL `DO` blocks)
is refused. A registered flatten's new genesis is exempt; the migrations
after it are not.

CI calls the script directly, not through `prek`, so `SKIP` cannot disable
it, and checks out with full history (`fetch-depth: 0`). The single-tree pin
test (`crates/ah-local-db/tests/migration_policy.rs`) stays as it is on every
branch; it proves the tree is self-consistent, which the range check assumes.

## The flatten

Serves: DBISO-REQ17, DBISO-REQ9, DBISO-REQ1, DBISO-REQ20, DBISO-REQ21.

A **flatten** replaces a migration set with one new genesis migration and
retires the old one ([Local-State-Isolation.md § Lineages and flattens](Local-State-Isolation.md#lineages-and-flattens)).
Each flatten needs an operator decision, recorded in its commit message and
in this section. The current one was decided on 2026-10-25 (operator: "I'm
happy to go through yet another migration flattening and nuke cycle to
resolve this mess"), to end the histories that the investigation of
2026-10-24 found tangled. It also settles `20260929000001`, back-dated below
`dev`'s `20260930000001`: it is folded into the new genesis and never
renumbered (operator, 2026-10-25: "As long as we are flattening the
migrations again, we can drop the rename idea").

The operator's decision of 2026-10-25 for `agents` ("we'll keep nuking the
databases and flatted the migrations") is the decision for each later
flatten that ships with a rewrite on `agents` while it is a release ref
([§ Release refs outside the `dev` gates](#release-refs-outside-the-dev-gates)),
so such a flatten is not recorded here again. The decision covers a root only
until its genesis runs in production (below). The commit message cites that
decision and names the released builds (release tags and fleet-pinned
commits) whose migrations it rewrites; those are the builds whose base sets
it generates ([§ The corpus](#the-corpus)). Any other flatten needs a decision
of its own.

**Never in production** (DBISO-REQ21). A flatten is a development-only
practice. A root whose genesis runs in production is never flattened: from
then on its schema moves only by forward migrations under the
[rules](#rules). A genesis runs in production when a production deployment
runs it, or when a production release has shipped with it: from that release
on, the lineage's local stores (`daemon.sqlite`, `state.db`) on every machine
that runs a released build are production databases too.

The roots and geneses that run in production are listed in
`crates/ah-local-db/migrations/production_geneses.toml`, one `[[production]]`
table each, with `root` and `version` written as in `retired_geneses.toml`. A
missing file lists nothing; a malformed one registers no flatten. A production
deployment's genesis is listed in the commit that the deployment first runs,
before the deployment is created. The first production release of a lineage
lists the geneses of both its SQLite and its PostgreSQL root in the commit it
ships from. An entry is never removed: the range check refuses a head that
lacks an entry of the target tip. Registration refuses a flatten that would
retire a listed genesis (see **Registered flatten** below), whatever else the
commit contains, and `ah-migrate` refuses to reset a production deployment's
database
([Local-State-Recovery.md § The lineage reset](Local-State-Recovery.md#the-lineage-reset)).

**Scope.**

| Migration set                                           | Flattened | Why                                                                                                                                                                                                                                                                                                                                                                                                                       |
| ------------------------------------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/ah-local-db/migrations` (SQLite)                | yes       | the daemon and state databases, until a production release of the lineage ships (DBISO-REQ21)                                                                                                                                                                                                                                                                                                                             |
| `crates/ah-local-db/migrations/postgres`                | yes       | both backends move together ([Database-Migrations.md](../docs/Database-Migrations.md) rule 4) while no production deployment or release runs its genesis (DBISO-REQ21); after that the SQLite root may be flattened alone, until its own genesis is listed; the databases of development deployments are reset by `ah-migrate` ([Local-State-Recovery.md § The lineage reset](Local-State-Recovery.md#the-lineage-reset)) |
| `crates/ah-notification-routing/migrations`             | no        | it has no tracking table and so no lineage to retire: its DDL is applied to an empty database and checked against the catalog on every start. Its tables live in `daemon.sqlite` and are reset with it and imported under its own policies; its four files stay, frozen                                                                                                                                                   |
| `platform/` crates (`ah-billing`, `ah-breakage-ingest`) | no        | each owns its own PostgreSQL database and lineage in the platform repository; nothing local and nothing here touches them                                                                                                                                                                                                                                                                                                 |

**What a flatten commit contains,** per flattened root:

1. A new genesis `<V>_genesis.up.sql` and `.down.sql`, where `<V>` is the
   flatten date followed by `000001` and is above every version on every
   release ref and on `origin/agents`. It is generated from the chain it
   replaces and proven equivalent to it, as the 2026-09-21 genesis was: the
   normalized catalogs the old chain produces are kept as
   `tests/fixtures/schema/lineage-<old genesis>-{sqlite,postgres}.snapshot`, pinned in the
   manifest by raw bytes, and `migration_policy.rs` re-derives the new
   genesis catalog on every run and compares.
2. The deletion of every other migration file of the root.
3. The old genesis appended to `crates/ah-local-db/tests/fixtures/retired_geneses.toml`
   (version, and every normalized checksum its genesis file had in any commit
   on `origin/agents`, plus, for `20260921000001`, the two raw-byte checksums
   of 2026-09-21). The version alone makes a database `retired`; the
   checksums are reported as evidence with the reset. The `LineagePolicy` in
   `ah-local-db` is generated from this file, and a test pins the two to each
   other. `ah-local-db`'s raw-byte transition entry goes away with the lineage
   it served.

   The file holds one `[[retired]]` table per flattened root and retired
   genesis, since the two backends' genesis files differ, and nothing else:

   ```toml
   [[retired]]
   root = "crates/ah-local-db/migrations"   # or ".../migrations/postgres"
   version = 20260921000001
   normalized_checksums = ["<96 lowercase hex digits>", ...]   # not empty
   raw_checksums = ["<96 lowercase hex digits>", ...]          # optional
   ```

   A file with any other key, a root that is not flattened, or a malformed
   checksum registers no flatten.

4. The manifest rewritten for the new files, and
   `MIGRATION_CHECKSUM_MANIFEST_SHA384` updated.

**Registered flatten.** The hooks and the range check accept the deletion of
frozen files only when, for that root, the head holds exactly one genesis,
above every version at the target tip, followed only by later migrations;
`retired_geneses.toml` at the head lists the target tip's genesis version
with the normalized checksum of the target tip's genesis file; the lineage
snapshot of the target tip's genesis for that root's backend
(`lineage-<old genesis>-sqlite.snapshot` or `-postgres.snapshot`) is present;
and `production_geneses.toml`, read at the target tip and at the head, lists
none of the geneses that `retired_geneses.toml` at the head lists for that
root. Anything else that touches a frozen file is refused. A flatten that
misses a condition is reported as an unregistered flatten naming what is
missing, or the file and version of the listed genesis, together with each
frozen file it deletes.

**Order of landing.** The flatten lands on `agents` in one push with the
lineage detection, classification and reset (DBISO-M3, DBISO-M4), never
apart from them: an `agents` build with the new genesis and today's runner
would refuse every pre-flatten database instead of resetting it, and a
build that classifies without the flatten would find every existing
database of the then-current genesis without an identity stamp and refuse
it as `unrecognized`
([Local-State-Channels.md § Rollout order](Local-State-Channels.md#rollout-order)).
Registration enforces the first half, because `retired_geneses.toml` and the
runner that reads it arrive together. The flatten reaches `dev` with the
next promotion, through the same rule.

## Fixture tests

Serves: DBISO-REQ14, DBISO-REQ8, DBISO-REQ17, DBISO-REQ5, DBISO-REQ20.

The fixture tests run a **candidate**, a `release`-channel build of the pull
request's merge commit made by the gate and never published, against a corpus
of populated databases written by earlier releases. They run with
`AH_TEST_ISOLATION=1` and explicit scratch roots, on copies of the fixtures.

### The corpus

A **fixture set** is one release's populated databases plus what its own read
paths returned for them:

| File                | Content                                                                                                                                                |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `daemon.sqlite.zst` | the daemon database, which also holds the notification-routing tables (`ah-notification-routing` shares the file), checkpointed so the `-wal` is empty |
| `state.db.zst`      | the state database, checkpointed                                                                                                                       |
| `readback.json`     | the canonical JSON of every read listed in that release's `tests/db-fixtures/readback.toml`                                                            |
| `MANIFEST.json`     | the generating commit and version string, genesis and head versions, workload id, SHA-256 of every file                                                |

The corpus holds:

- **one set per promotion**: the set of each commit that became `dev`'s tip
  through a merge, from the flatten on. A release built from `stable` has the
  migration set of some `dev` tip (rule 1), so its databases have a schema
  the corpus already covers;
- **base sets of each retired genesis**: for `20260921000001`, databases
  written by the newest release tag before the flatten (on `agents`), by the commit fleets pinned last before it, by
  `dev`'s last pre-flatten tip, and one whose history mixes in dev-lineage
  migrations the way the 2026-10-24 fleet databases do. Pre-flatten commits have no
  seeding workload or `readback.toml` (and those before DBISO-M1 no `ah-release` output), so these
  sets are generated once, by the generator of the flatten commit: it builds
  the old commit's `ah-release` output (its default package before DBISO-M1) and drives it with a legacy workload
  limited to the CLI commands that binary has, and `MANIFEST.json` records
  both commits. At a later flatten, the newest three sets of the genesis it
  retires become that genesis's base sets. A genesis that never reached
  `dev` (one that an `agents` flatten created and a later `agents` flatten
  retired) has no promotion sets, yet fleets ran it; its base sets are
  generated the same way, by the retiring flatten's generator, from the
  newest release tag and the last fleet-pinned commit of that genesis, as
  that flatten's commit message names them. Without them the promotion that
  brings the flatten fails closed ([§ Fails closed](#fails-closed)).

Releases cut from `agents` during the interim get no set: the corpus follows
`dev`, and the base sets cover what the interim's releases wrote.

**PostgreSQL** has a corpus of its own, of hosted databases
([§ Hosted rollback](#hosted-rollback)).

### Generating a fixture set

`just db-fixtures-generate <dev commit>`:

1. Builds `ah-release` at that commit (through Nix, so a cached build is
   reused).
2. Runs that commit's seeding workload (`tests/db-fixtures/workload/`) with
   that binary: it drives the product's own CLI and daemon REST API to create
   sessions and tasks, account-limit windows, workspaces, feedback and
   notification routes, and whatever else the schema stores. It runs
   hermetically: a fixed synthetic `HOME` (`/tmp/ah-fixture-home`), the
   repository's mock agents and mock LLM server, no network, synthetic
   account names (`fixture-account-1`, ...) and mock credentials only.
3. **Coverage check.** Every table whose import policy is not `skip` has at
   least one row, unless the workload lists it as unseeded with a reason;
   otherwise generation fails.
4. Records `readback.json` through that binary's read paths, stops the
   daemon, and checkpoints both databases.
5. **Content check.** Dumps both databases as text and refuses the set if the
   repository's secret-pattern scan finds anything, or if the dump contains
   the generating machine's user name, home directory or host name.
6. Compresses the files and writes `MANIFEST.json`.

### Storage and pinning

Fixture sets live in a separate repository, `agent-harbor-db-fixtures`
([open question 1](#open-questions)):

```text
genesis-<version>/<yyyymmdd>-<dev commit, 12 hex>/{daemon.sqlite.zst,state.db.zst,readback.json,MANIFEST.json}
genesis-<version>/base-<name>/{daemon.sqlite.zst,state.db.zst,readback.json,MANIFEST.json}
```

This repository pins it in `tests/db-fixtures/fixtures.lock.toml`: the
fixture repository's URL and commit, and for each set its path and the
SHA-256 of each file. The gate fetches exactly that commit
(`git fetch --depth 1 <url> <commit>`) into a cache directory and verifies
every hash before any test reads a file.

### Upgrade test

For every set of the current genesis, and every base set of each retired
genesis: place copies of the set's files as `$AH_HOME/daemon.sqlite` and
`$AH_HOME/state.db` in a scratch `AH_HOME`, and run the candidate.

- **Same genesis.** The candidate classifies each store `behind` or
  `current` and migrates in place.
- **Retired genesis.** The candidate classifies each store `retired` and
  resets it. Asserted in addition: the quarantine holds the set's files
  byte-identical (main file and `-wal`); the new stores carry the current
  genesis and a stamp; `ah_store_imports` records a `reset` with every
  consumer's import complete; the reset notice is printed exactly once over
  two commands.

Then for both: `PRAGMA integrity_check` is `ok` and `PRAGMA
foreign_key_check` is empty on both stores; `ah health` reports `ok` for both;
the candidate's reads (its own `readback.toml`) contain every entity of the
set's `readback.json` whose table has an import policy that is not `skip`,
matched by identity, with every field the candidate still exposes equal. A
missing entity or a changed or missing field fails the test, unless
`readback.toml` declares that field's rename or removal, which is then a
reviewed change. Finally, the candidate's seeding workload runs once more on
the stores and reads the new entities back.

This is what turns "the migrations apply" into "the data survives": a
migration that drops, truncates or rewrites data with allowed statements, an
import policy that loses rows across a flatten, or a read path that no longer
finds old rows fails the test.

### Rollback test

For each of the newest three sets of the current genesis (see
[open question 2](#open-questions)), with the binary `B` of the commit that
generated it (`ah-release` at that commit, through Nix; the fixture workflow
pushes that closure to the project's Attic binary cache when it generates the
set, so the gate substitutes it instead of rebuilding three releases per pull
request):

1. The candidate opens a copy of the set, migrates it, and runs its write
   workload.
2. `B` opens the result. It must classify both stores `ahead` (or `current`
   for a store the candidate adds no migration to), start its daemon, return
   every entity of the set's `readback.json` and the entities the candidate
   wrote (in the fields `B` knows), and run its own write workload without
   error.
3. The candidate opens the stores again, classifies them `current`, and reads
   back what `B` wrote.

"Rollback" therefore means: an earlier release of the same lineage opens and
uses a database after the candidate ran on it, and the candidate can take it
back. **Across a flatten** (the candidate's genesis is newer than the set's),
step 2 asserts instead that `B` refuses the candidate's stores and that their
bytes are unchanged after `B` ran, and that `B`, given the quarantined
originals restored by the documented procedure
([Local-State-Recovery.md § Rollback across a flatten](Local-State-Recovery.md#rollback-across-a-flatten)),
starts and reads its set (DBISO-REQ20). A change that is not backward
compatible thus never passes as an in-place migration.

### Hosted rollback

A hosted deployment rolls back by running the previous server release against
the database the newer release migrated; no down migration runs. The gate
keeps a PostgreSQL corpus: `pg_dump` snapshots of representative hosted
databases, one per supported schema era, with data shaped like production but
containing none of it. A snapshot is generated by a hosted seeding workload
against an ephemeral PostgreSQL, passes the content check of
[§ Generating a fixture set](#generating-a-fixture-set), and is stored in the
fixture repository and pinned in `fixtures.lock.toml` like the SQLite sets.

For each promotion, the test restores each corpus snapshot into an ephemeral
PostgreSQL, migrates it with the candidate release (its PostgreSQL migrations
and data steps), then starts each of the newest three server releases against
the result and runs their read-and-write smoke suite. A release that fails on
any snapshot blocks the promotion. The rollback binaries come from the Attic
cache as in [§ Rollback test](#rollback-test), and a missing snapshot, an
unpinned or changed file or a release that cannot be built fails the job as
[§ Fails closed](#fails-closed) says.

### Adding a set at promotion

- After a pull request lands on `dev`, `.github/workflows/db-fixtures.yml`
  (on push to `dev`) generates the set of the new tip and pushes it to the
  fixture repository with that repository's deploy key.
- The next promotion branch (`agents-to-dev-<date>`) or hotfix branch updates
  `fixtures.lock.toml` to the fixture repository commit that contains it
  (`just db-fixtures-lock`), and the change reaches `agents` when `dev` is
  merged back.

### Fails closed

The fixture job fails, naming the missing piece and the command that supplies
it, when: `fixtures.lock.toml` is missing or names no set; the fixture
repository or the pinned commit cannot be fetched; a file's hash differs; the
lock has no set for the pull request's base (`dev`'s tip; for the promotion
that brings a flatten, a base set of each genesis it retires), so the release
the candidate would follow is untested (`just db-fixtures-generate <base>`,
then `just db-fixtures-lock`); a rollback binary cannot be built; or a set does
not decompress. It never skips a set, and it asserts that it ran at least one
upgrade case and one rollback case, and, while the lock holds base sets of a
retired genesis, at least one reset case.

## Open questions

1. **Resolved 2026-10-25 (operator, accepted recommendation): the fixture
   repository** is `agent-harbor-db-fixtures`. Its owner, whether files go
   through Git LFS, and who holds the deploy key the `dev` workflow pushes
   with are confirmed when it is created, a setup task of DBISO-M8. Nothing
   has been created.
2. **Resolved 2026-10-25 (operator, accepted recommendation): retention and
   the rollback window.** The upgrade test reads every set of the current
   genesis plus the base sets of each retired genesis; the rollback test
   covers the newest three releases (each needs its own binary). Rollback to
   an older release of the lineage rests on the statement allow-list.
3. **Resolved 2026-12-04 (operator): hosted PostgreSQL has a corpus and a
   three-release rollback test** ([§ Hosted rollback](#hosted-rollback)).
   There is no import from a renamed retired database: a production database
   is never flattened (DBISO-REQ21).
4. **Resolved 2026-10-26 (operator, approved): the backfill carve-out of
   rule 3.** A migration may backfill a column it adds: an `UPDATE` of an
   existing table that sets only columns added by the same migration is
   inside the allow-list. Every other `UPDATE` of existing data still needs a
   flatten. DBISO-M10 relies on it; the range check implements it there
   (until then it refuses such a backfill, the stricter side).

## Implementation

Entry points (the fixture tooling and the flatten are planned):

- Range check and hooks (implemented, DBISO-M5):
  `scripts/hooks/check-migrations-append-only.py` (the commit hook, `--range`,
  `--target`, `--require-in`, `--release-tags`, `--pre-push`, flatten
  registration and the reading of `retired_geneses.toml`),
  `.pre-commit-config.yaml` (`migrations-append-only` in the `pre-commit`
  stage, `migrations-release-tags` in the `pre-push` stage, which `prek
install` installs), `release-refs.toml`,
  `.github/workflows/migration-promotion-gate.yml`; tests
  `scripts/test_check_migrations_append_only.py` (`just
test-migration-range-check`) and `tests/migration_promotion_gate_contract.py`
  (`just test-migration-promotion-gate-contract`). The ancestry check in
  `release.yml` and `publish-release.yml` is DBISO-M1's.
- The flatten: the new genesis files, `retired_geneses.toml`,
  `production_geneses.toml`, the lineage snapshots, `migration_policy.rs`.
- Fixture tooling: `tests/db-fixtures/` (workload, `readback.toml`,
  `fixtures.lock.toml`), the `just db-fixtures-generate`,
  `just db-fixtures-lock` and `just test-db-fixtures` recipes,
  `.github/workflows/db-fixtures.yml`.
- Embedded digest (implemented, DBISO-M7): `crates/ah-local-db/build.rs`,
  `crates/ah-notification-routing/build.rs`, the platform crates' `build.rs`,
  `crates/ah-db-migrations/src/{embedded_set,build_script}.rs`, the `ah health`
  Local state build entry (`crates/ah-cli/src/health/local_state.rs`), and
  `just test-incremental-migration-embedding`.

## Key Integration Tests

Listed in the milestone file under DBISO-M5, DBISO-M7, DBISO-M8 and
DBISO-M10. DBISO-M5's and DBISO-M7's exist.
