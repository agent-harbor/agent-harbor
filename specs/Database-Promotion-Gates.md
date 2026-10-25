---
title: Database Migration Rules and Promotion Gates
status: Draft
last_updated: 2026-10-25
---

# Database Migration Rules and Promotion Gates

> **Status:** ☐ Planned. Part of the DBISO initiative: the requirements are in
> [Local-State-Isolation.md](Local-State-Isolation.md#authoritative-requirements),
> the milestones (DBISO-M5, DBISO-M7, DBISO-M8) in
> [2026-10-24-Local-State-Isolation.milestones.org](../milestones/2026-10-24-Local-State-Isolation.milestones.org).
> The contributor procedure is in
> [Database-Migrations.md](../docs/Database-Migrations.md).

## Overview

Release builds come only from commits on `dev` and `stable`
([Local-State-Isolation.md § Build channels](Local-State-Isolation.md#build-channels)),
so `dev` is where a migration stops being changeable. Below `dev`, on
`agents` and on branches, migrations change freely and the gates are cheap
local checks: `agents` has no CI, by the branching policy of the Metacraft
development guidelines ("`agents` Has No CI: Local Gates Only"). The hard gates
run on every pull request into `dev`, which is how every change reaches it.
Besides tree checks, they include tests that run the candidate release
against populated databases written by earlier releases, and run earlier
releases against databases the candidate migrated.

## Rules

Serves: DBISO-AREQ9, DBISO-AREQ10, DBISO-AREQ11, DBISO-AREQ8, DBISO-AREQ14.

1. **Changeable until `dev`, frozen from `dev`.** A migration file present in
   the tree of `dev`'s tip never changes version, name or normalized SQL, and
   is never deleted. Migrations reach `stable` only through `dev`: the branching
   policy lets a hotfix branch from `stable` and reach `dev` by merge
   afterwards, but every migration file in the head of a pull request into
   `stable` must already be on `dev`'s tip, identical in normalized SQL, so a
   hotfix that needs a migration lands on `dev` first. Release tags are on `dev` or `stable` (rule 5), so the
   freeze covers every release. On `agents` and other branches a migration
   may be renumbered, edited, squashed or deleted until a promotion takes it
   to `dev`. The databases that applied the earlier form are integration and
   dev stores, which [refuse it and are repaired](Local-State-Recovery.md#repair)
   (DBISO-AREQ13).
2. **Promotion order is version order.** Every migration a pull request into
   `dev` adds has a version above every version in its migration root at
   `dev`'s tip, and no version repeats across migration roots that share a
   store. Rationale for a promotion-time check over a runner that tolerates
   out-of-order migrations: a tolerant runner applies the same set in
   different orders on different machines, so the schema depends on history
   and correctness depends on every pair of migrations commuting, which no
   check can establish for data migrations. Checking at promotion keeps "the
   schema is a function of the version set" true for every release and costs
   a renumber on `agents`, which rule 1 allows. There is no out-of-order
   allow-list: a back-dated migration is renumbered before it reaches `dev`,
   and `dev`'s history since the genesis migration (`20260921000001`) landed
   in version order.
3. **Backward compatible within an epoch.** A migration added to `dev` may
   only add tables, add columns that are nullable or have a default, add
   indexes on new tables or non-unique indexes on existing ones, add views and
   triggers that do not reject writes valid under the previous schema, and
   insert seed rows. Anything else starts a new
   [schema epoch](Local-State-Isolation.md#schema-epochs). The check is a
   statement allow-list over the normalized SQL; a trigger body containing
   `RAISE` is outside the list. The allow-list is necessary, not sufficient:
   a data rewrite expressed with allowed statements is caught by the
   [fixture tests](#fixture-tests).
4. **Exact embedding.** `ah-local-db` (and every other crate that embeds
   migrations with `sqlx::migrate!`) has a `build.rs` that emits
   `cargo:rerun-if-changed=<migration root>` for each root (Cargo rescans a
   directory for any change, additions included) and compiles in a SHA-384
   digest of the sorted `(path, normalized checksum)` list. `ah health` prints
   the head version and digest; a test compares the digest with the tree.
5. **Release builds come from `dev` and `stable`.** The `release` channel is
   set only by `release.yml`'s build jobs after its ancestry and clean-checkout
   check, and by the `ah-release` Nix output, which refuses a dirty tree; and
   `publish-release.yml` publishes only a run whose commit passes the same
   ancestry check. No uncommitted or not-yet-promoted migration reaches release
   state by design. The one exception is the gate's own candidate build below,
   which is never published.
6. **Upgrade and rollback are proven at promotion** by the
   [fixture tests](#fixture-tests).

## Gates by branch

Serves: DBISO-AREQ9, DBISO-AREQ10, DBISO-AREQ14.

| Where                                                            | What it checks                                                                                                                                                                                                                                                     | Effect                                                                                 |
| ---------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------- |
| `pre-commit` hook `migrations-append-only` (local, every branch) | Static only, no network: file naming and up/down pairing; no duplicate version in the tree; both backends paired; a file present in the locally known `origin/dev` is unchanged in normalized SQL. Warns when an added version is not above `origin/dev`'s maximum | Blocks the commit; `SKIP` is honoured, as for every local hook                         |
| Pull request into `dev`, and its merge queue (CI, required)      | The [range check](#the-range-check) against `dev`'s tip; the [fixture tests](#fixture-tests); the embedded-digest test                                                                                                                                             | Blocks the merge; the job does not read `SKIP`                                         |
| Pull request into `stable` (CI, required)                        | The range check against `stable`'s tip; every migration file at the head is on `dev`'s tip, identical (rule 1); the fixture upgrade test                                                                                                                           | Blocks the merge; the job does not read `SKIP`                                         |
| Release workflows (`release.yml`, `publish-release.yml`)         | The tagged or dispatched commit is an ancestor of `origin/dev` or `origin/stable`, and `release.yml`'s checkout is clean                                                                                                                                           | `release.yml`: no `release`-channel build; `publish-release.yml`: nothing is published |

The two pull request gates are one job, `migration-promotion-gate`, in its own
workflow, `.github/workflows/migration-promotion-gate.yml`, triggered by
`pull_request` into `dev` and `stable` and by `merge_group`. It is not part
of `ci.yml`, whose `pull_request` trigger covers only `dev`. Like every
workflow here it has no trigger on `agents`, which
`tests/agents_branch_ci_contract.py` pins.

The commit hook needs no fetch: it compares against the `origin/dev` ref the
checkout already has, so it can be stale, and then the pull request gate is
the one that refuses. Nothing runs on `pre-push` and nothing runs in CI for
`agents`. When reprobuild's push gateway enforces the pre-commit checks at
receive time (the branching policy's target state), the commit hook's checks
become enforced on `agents` as well, with no change here.

### The range check

`scripts/hooks/check-migrations-append-only.py --range <base>..<head> --target
<ref>` compares trees, not a staged diff:

- `<base>` is the merge base of `<head>` with the target ref's tip. Files
  present in the target tip's tree must be present and byte-identical in
  normalized SQL at `<head>` (rule 1), and so must their lines in the
  checksum manifest (`crates/ah-local-db/tests/fixtures/migration_checksums.sha384`);
  recomputing the manifest in the same change does not help;
- files at `<head>` that the target tip does not have are checked against the
  target tip's maximum version per root, for duplicates across roots sharing
  a store, against their own manifest lines, and against the epoch statement
  allow-list (rules 2 and 3);
- the check runs on the tree a merge produces, so a merge commit that
  combines two already-checked parents is evaluated on its result, without
  the false positive of a per-commit diff.

CI calls the script directly, not through `prek`, so `SKIP` cannot disable
it, and checks out with full history (`fetch-depth: 0`) so that the merge base
and the target tip exist. The single-tree pin test
(`crates/ah-local-db/tests/migration_policy.rs`) stays as it is on every
branch; it proves the tree is self-consistent, which the range check assumes.

### The first promotion

Checked 2026-10-25: `dev`'s first-parent history since the genesis migration
is in version order, and `agents` changes no migration file that `dev`'s tip
has (it only adds). But `agents` adds `20260929000001` (landed 2026-09-30 in
`e3726eb6a`), below `dev`'s maximum `20260930000001`, so once the range
check exists (DBISO-M5) it refuses every promotion until that migration is
renumbered. Every release since
`v0.6.2` was tagged on `agents` and applied it to the legacy files, so a
renumber in a pre-spec build would lock those installations out. It is
renumbered in the same promotion that brings epoch 2, whose stores are
created fresh and filled by import
([Local-State-Isolation.md § Schema epochs](Local-State-Isolation.md#schema-epochs)),
and not before.

## Fixture tests

Serves: DBISO-AREQ14, DBISO-AREQ8, DBISO-AREQ15, DBISO-AREQ5.

The fixture tests run a **candidate**, a `release`-channel build of the pull
request's merge commit made by the gate and never published, against a
corpus of populated databases written by earlier releases. They run with
`AH_TEST_ISOLATION=1` and explicit scratch roots, on copies of the fixtures.

### The corpus

A **fixture set** is one release's populated databases plus what its own read
paths returned for them:

| File                     | Content                                                                                                                                                |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `daemon.e<N>.sqlite.zst` | the daemon database, which also holds the notification-routing tables (`ah-notification-routing` shares the file), checkpointed so the `-wal` is empty |
| `state.e<N>.db.zst`      | the state database, checkpointed                                                                                                                       |
| `readback.json`          | the canonical JSON of every read listed in that release's `tests/db-fixtures/readback.toml`                                                            |
| `MANIFEST.json`          | the generating commit and version string, schema epoch and head versions, workload id, SHA-256 of every file                                           |

Every store that has migrations has a file in every set. The corpus holds:

- **one set per promotion**: the set of each commit that became `dev`'s tip
  through a merge, from the first epoch-2 release on. A release built from
  `stable` has the migration set of some `dev` tip (rule 1), so its databases
  have a schema the corpus already covers;
- **legacy sets** (epoch 1), for the rollout import: databases written by the
  last pre-spec release tag (`v0.6.16` today, on `agents`) and by `dev`'s last
  pre-spec tip, and one whose history mixes in dev-lineage migrations the way
  the 2026-10-24 fleet databases do. Pre-spec commits have no `ah-release`
  output, seeding workload or `readback.toml`, so legacy sets are generated
  once, by the generator of the commit that introduces it: it builds the old
  commit's default Nix package and drives it with a legacy workload limited to
  the CLI commands that binary has, and `MANIFEST.json` records both commits.

**PostgreSQL** (the hosted backend of the same migration set) is not in the
corpus: its migrations keep today's policy suite against an ephemeral
PostgreSQL at promotion, and a hosted deployment's rollback is a server
fleet's, not one machine's. See [open question 3](#open-questions). The
platform repository's own databases (billing, breakage ingest) are outside
this repository's gate.

### Generating a fixture set

`just db-fixtures-generate <dev commit>`:

1. Builds `ah-release` at that commit (through Nix, so a cached build is
   reused).
2. Runs that commit's seeding workload (`tests/db-fixtures/workload/`) with
   that binary: it drives the product's own CLI and daemon REST API, the way
   an operator would, to create sessions and tasks, account-limit windows,
   workspaces, feedback and notification routes, and whatever else the
   schema stores. It runs hermetically: a fixed synthetic `HOME`
   (`/tmp/ah-fixture-home`), so stored absolute paths are synthetic and
   identical across runs; the repository's mock agents and mock LLM server,
   no network; synthetic account names (`fixture-account-1`, ...) and mock
   credentials only.
3. **Coverage check.** Every table whose import policy is not `skip` has at
   least one row, unless the workload lists it as unseeded with a reason;
   otherwise generation fails. A new table therefore needs workload coverage
   before its first promotion.
4. Records `readback.json` through that binary's read paths, stops the
   daemon, and checkpoints both databases.
5. **Content check.** Dumps both databases as text and refuses the set if the
   repository's secret-pattern scan finds anything, or if the dump contains
   the generating machine's user name, home directory or host name. Fixtures
   hold synthetic data only.
6. Compresses the files and writes `MANIFEST.json`.

The workload and `readback.toml` are versioned with the code, so each set is
generated and read back by the release that wrote it.

### Storage and pinning

Fixture sets are binary and grow with every promotion, so they live in a
separate repository, `agent-harbor-db-fixtures` (placeholder name, see
[open question 1](#open-questions)), not in this one's history:

```text
epoch-2/<yyyymmdd>-<dev commit, 12 hex>/{daemon.e2.sqlite.zst,state.e2.db.zst,readback.json,MANIFEST.json}
legacy/<name>/{daemon.sqlite.zst,state.db.zst,readback.json,MANIFEST.json}
```

This repository pins it in `tests/db-fixtures/fixtures.lock.toml`: the
fixture repository's URL and commit, and for each set its path and the
SHA-256 of each file. The gate fetches exactly that commit
(`git fetch --depth 1 <url> <commit>`) into a cache directory and verifies
every hash before any test reads a file.

### Upgrade test

For every set of the current epoch, the newest set of each earlier epoch, and
every legacy set:

1. Place copies of the set's files in a scratch `AH_HOME` under the names the
   candidate resolves there (for a legacy set, as `$AH_HOME/daemon.sqlite` and
   `$AH_HOME/state.db`, the legacy files of that location, with the epoch-2
   stores `absent`).
2. Run the candidate. It classifies each store `behind` or `current` (for
   earlier-epoch and legacy sets, `absent`, and it imports), and migrates.
3. Assert: `PRAGMA integrity_check` is `ok` and `PRAGMA foreign_key_check` is
   empty on both stores; `ah health` reports `ok` for both; the candidate's
   reads (its own `readback.toml`) contain every entity of the set's
   `readback.json`, matched by identity, with every field the candidate still
   exposes equal. A missing entity or a changed or missing field fails the
   test, unless `readback.toml` declares that field's rename or removal, which
   is then a reviewed change. For legacy and earlier-epoch sets, the source
   files are byte-identical afterwards.
4. Run the candidate's seeding workload once more on the migrated stores and
   read the new entities back.

This is what turns "the migrations apply" into "the data survives": a
migration that drops, truncates or rewrites data with allowed statements, or a
read path that no longer finds old rows, fails step 3.

### Rollback test

For each of the newest three sets of the current epoch (see
[open question 2](#open-questions)), with the binary `B` of the commit that
generated it (`ah-release` at that commit, through Nix; the fixture workflow
pushes that closure to the project's Attic binary cache when it generates the
set, so the gate substitutes it instead of rebuilding three releases per pull
request):

1. The candidate opens a copy of the set, migrates it, and runs its write
   workload.
2. `B` opens the result. Within the same epoch it must classify both stores
   `ahead` (or `current` for a store the candidate adds no migration to),
   start its daemon, return every entity of the set's
   `readback.json` and the entities the candidate wrote (in the fields `B`
   knows), and run its own write workload without error.
3. The candidate opens the stores again, classifies them `current`, and reads
   back what `B` wrote.

"Rollback" therefore means: an earlier release of the same epoch opens and
uses a database after the candidate ran on it, and the candidate can take it
back. When the candidate starts a new epoch, step 2 asserts instead that `B`'s
own file is byte-identical to before the candidate ran, and that `B` starts
and reads its set; the candidate's import of it is covered by the upgrade
test. A breaking change thus never passes as an in-place migration.

### Adding a set at promotion

- After a pull request lands on `dev`, the workflow
  `.github/workflows/db-fixtures.yml` (on push to `dev`) generates the set of
  the new tip and pushes it to the fixture repository with that
  repository's deploy key.
- The next promotion branch (`agents-to-dev-<date>`) or hotfix branch updates
  `fixtures.lock.toml` to the fixture repository commit that contains it
  (`just db-fixtures-lock`), and the change reaches `agents` when `dev` is
  merged back.

### Fails closed

The fixture job fails, naming the missing piece and the command that supplies
it, when: `fixtures.lock.toml` is missing or names no set; the fixture
repository or the pinned commit cannot be fetched; a file's hash differs; the
lock has no set for the pull request's base (`dev`'s tip; for the first
epoch-2 promotion, the legacy set of that tip), so the release the candidate
would follow is untested (`just db-fixtures-generate <base>`, then
`just db-fixtures-lock`); a rollback binary cannot be built; or a set does not
decompress. It never skips a set, and it asserts that it ran at least one
upgrade and one rollback case.

## Open questions

1. **Decision Needed: the fixture repository.** Name (placeholder
   `agent-harbor-db-fixtures`), owner, whether files go through Git LFS, and
   who holds the deploy key the `dev` workflow pushes with. Nothing has been
   created.
2. **Decision Needed: retention and the rollback window.** Proposed: the
   upgrade test reads every set of the current epoch (cheap: one candidate,
   small files) plus the newest set of each earlier epoch and the legacy sets;
   the rollback test covers the newest three releases (each needs its own
   binary). Rollback to an older release of the epoch then rests on the
   statement allow-list.
3. **Decision Needed: PostgreSQL fixtures.** Whether hosted deployments need
   their own corpus (`pg_dump` sets restored into the ephemeral PostgreSQL)
   and their own rollback test. Proposed: not in this initiative.

## Implementation

Planned entry points (none exist yet):

- Range check and commit hook: `scripts/hooks/check-migrations-append-only.py`
  (`--range`, `--target`), `.pre-commit-config.yaml`,
  `.github/workflows/migration-promotion-gate.yml`, the ancestry check in
  `release.yml` and `publish-release.yml`.
- Fixture tooling: `tests/db-fixtures/` (workload, `readback.toml`,
  `fixtures.lock.toml`), the `just db-fixtures-generate`,
  `just db-fixtures-lock` and `just test-db-fixtures` recipes,
  `.github/workflows/db-fixtures.yml`.
- Embedded digest: `crates/ah-local-db/build.rs`.

## Key Integration Tests

Planned; listed in the milestone file under DBISO-M5, DBISO-M7 and DBISO-M8.
