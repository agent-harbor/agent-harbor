# Database Migrations

This document is the policy for the schema migrations of the product databases
managed by `ah-local-db` (SQLite for local single-user installations,
PostgreSQL for hosted deployments) and by `ah-notification-routing` (SQLite,
same file as the daemon database). It is enforced by
`crates/ah-local-db/tests/migration_policy.rs`, the
`migrations-append-only` hook (commit and push), and the same script's range
check and the fixture tests in the required gate of every pull request into
`dev`; read them when changing anything under a migration directory.

The product requirements these rules exist for are in
[Local-State-Isolation.md](../specs/Local-State-Isolation.md): a released
build must always open its own state, whatever other build ran on the machine
(DBISO-AREQ1). Release builds are built only from commits on the
[release refs](../specs/Local-State-Channels.md#release-refs), so the rules
below that protect release databases bind from the moment a migration enters
the **freeze set**, the migrations at `dev`'s tip (DBISO-AREQ9). Outside the
freeze set a migration may still be rewritten. While releases are also cut
from `agents` (during this campaign), a rewrite there that affects a released
`agents` build must ship with a flatten (rule 6). The one sanctioned rewrite of a frozen
migration is a [flatten](#flattening). The
gates are specified in
[Database-Promotion-Gates.md](../specs/Database-Promotion-Gates.md). What a
build does when it meets a database of a retired lineage (an automatic, loud
reset with import) or one it does not recognize (a loud refusal, an explicit
`ah db repair`) is defined in Local-State-Isolation.md and
Local-State-Recovery.md, not here.

## The shared runner: `ah-db-migrations`

There is one implementation of this policy, the `ah-db-migrations` crate
(`crates/ah-db-migrations`). It normalizes and checksums SQL, plans what is
pending against the recorded history (refusing dirty, unknown, modified and
back-dated rows), applies each pending migration with its tracking row in one
transaction, classifies a database as empty / current / legacy, and recreates
legacy databases (SQLite file deletion, PostgreSQL `DROP`/`CREATE DATABASE`).
Every consumer hands it data only:

- its migration files, embedded with `sqlx::migrate!` (a `Migrator`);
- a `MigrationConfig`: the **tracking table** it records into, the **product
  marker tables** that identify a legacy database of its product when no
  tracking table exists, the **legacy tracking tables** (by default SQLx's
  `_sqlx_migrations`) whose presence marks a legacy database, and a
  `TransitionPolicy` listing the versions a retired runner of its own once
  recorded with raw-byte checksums (empty for every new consumer).

`ah-local-db` is one consumer (`crates/ah-local-db/src/migrations.rs`:
`MIGRATION_CONFIG`, the two migrators and thin wrappers that map the runner's
errors onto `ah_local_db::Error`); the billing database in the platform
repository (`platform/crates/ah-billing`, its own database behind
`BILLING_DATABASE_URL`) is the second.

### Tracking-table rule for shared databases

The tracking table defaults to `ah_schema_migrations`
(`ah_db_migrations::DEFAULT_TRACKING_TABLE`). A consumer that **owns its
database outright** keeps the default. Consumers that **share one database or
one SQLite file must each use a distinct tracking table**
(`MigrationConfig::with_tracking_table`), because the runner refuses a history
that mentions versions it does not embed (`was previously applied but is
missing in the resolved migrations`): two migration sets recorded in the same
table would refuse each other on every open. The runner validates the name
(`[A-Za-z_][A-Za-z0-9_]*`; it is interpolated into DDL) and refuses a name
that is also listed as a legacy tracking table or a product marker table. Both
cases are covered by `crates/ah-db-migrations/tests/runner.rs`.

### Concurrent SQLite opens: the `.migrate.lock` sibling

SQLite has no advisory locks, so `ah-local-db` serializes the openers of one
file with a `flock` on `<db>.migrate.lock`. That covers every `ah-local-db`
opener on the host: the daemon, each `ah` command and each agent launch. The
notification store (`ah-notification-routing`) opens the same file through its
own pool and takes no `flock`.

The holder keeps the lock for its whole open: the migration pool, the legacy
check, the switch to WAL, the migrations and the runtime pool. A holder stuck
behind a busy database (the busy timeout is 60 s per statement) therefore
held up every later opener. Fleet launches went blank for minutes this way
(issue `2026-11-03-an-ah-agent-launch-hangs-blank-after-its-daemon-is-replaced`).
Three rules keep that from recurring:

- **An open with nothing to do takes no lock.** It first looks at an
  existing file through one read-only connection
  (`ah_db_migrations::sqlite_migrations_are_current`). It skips the lock and
  the migration pool when all of these hold:
  - the file is already in WAL mode;
  - it is tracked by this build's table, so it is neither empty nor legacy;
  - planning finds no pending migration and no checksum to rewrite.

  Any doubt sends the open down the locked path, which reports the problem
  as before. That includes a check that fails transiently, which then makes
  a no-op open wait like before. Readers of a WAL database do not wait for
  writers, so a busy database does not stall the check. It can wait briefly
  in the rarer cases that do block readers (recovery, a journal-mode
  switch): each statement waits at most 2 s, and SQLite gives up on a
  contended read after about 10 s.

  Known window: an opener deleting a legacy database under the lock can
  overlap a check that has the old file open without the lock. The check's
  connection only reads, and SQLite does not checkpoint into a moved file,
  but on Windows the open handle makes the deletion fail. That opener then
  fails once and the next open succeeds. Legacy deletion is one-time per
  host.

- **A waiter says whom it waits for.** The lock is retried without blocking.
  After 2 s, and every 30 s after that, the waiter logs the holder's pid and
  command line, read from `/proc/locks` on Linux. Builds from before this
  rule still take the lock on every open, so on a fleet that runs mixed
  versions a holder can still be a no-op open of an older build.
- **An open that can do without the database is bounded.**
  `Database::open_with_migration_lock_wait(…, MigrationLockWait::AtMost(d))`
  gives up after `d`, covering the lock and the rest of the open. If it gives
  up while waiting for the lock, the error names the holder; if it gives up
  later in the open, the error says the open took too long. Giving up
  mid-migration releases the lock before the SQLite statement in flight has
  finished, so the next opener can meet a migration that committed after all,
  and fail once on it. Each migration is its own transaction, so nothing is
  left half-applied. The bound also cuts a first open's genesis migration on
  a slow disk: that caller then goes on without the database, and a later
  open completes the migration. An agent launch's optional opens use this
  bound, so the launch starts its agent and logs what it went without. These
  opens are:
  - the workspace-feed mirror;
  - the session row (every `RunSessions::open`, `ah review`'s included);
  - account affinity;
  - the prompt snapshot;
  - the limit check, which runs after the agent exits.

  `Database::open` still waits as long as it takes, which a daemon starting
  up must do.

## Layout

| Root                                           | Backend    | Applied by                                                                                                                                                                   |
| ---------------------------------------------- | ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/ah-local-db/migrations/*.sql`          | SQLite     | `ah_db_migrations::run_sqlite_migrations` via `ah_local_db::migrations::run_sqlite_migrations` on every open                                                                 |
| `crates/ah-local-db/migrations/postgres/*.sql` | PostgreSQL | `ah_db_migrations::run_postgres_migrations` via `ah_local_db::migrations::run_postgres_migrations` (open paths and the `ah-migrate` one-shot)                                |
| `crates/ah-notification-routing/migrations/`   | SQLite     | `NotificationStore::run_migrations` (raw DDL applied to an empty database and validated against the catalog on every start; no tracking table, not yet on the shared runner) |

`ah-local-db` migration files follow SQLx's reversible naming,
`<version>_<description>.up.sql` plus a matching `.down.sql`, and are embedded
by `sqlx::migrate!`. `<version>` is `YYYYMMDD` followed by a six-digit sequence (date plus a six-digit
sequence). Applied migrations are recorded in the `ah_schema_migrations` table
with the checksum of the migration's normalized SQL (see
[Checksums](#checksums)).

The first migration of both sets is `20260921000001_genesis`: the complete
schema, generated from the incremental chain that preceded it (2026-02-08 ..
2026-09-19) and proven equivalent to it before that chain was deleted. The
proof is kept: `tests/fixtures/schema/chain-*.snapshot` are the normalized
catalogs the chain produced, and `migration_policy.rs` re-derives the genesis
catalog on every run and compares it line by line. The planned
[flatten](#flattening) repeats this procedure with a new genesis.

## Rules

1. **The meat of a migration is immutable once it is in the freeze set; its
   comments are not.** The runner records the checksum of a migration's _normalized_ SQL
   when it applies it and refuses to open a database whose file no longer
   normalizes to the same text (`was previously applied but has been
modified`). Changing a statement, keyword, literal or identifier of a
   migration therefore breaks every database that already applied it;
   rewording, adding or removing `--`/`/* */` comments, or reformatting
   whitespace between tokens, does not and is always allowed. Once a migration
   is in the freeze set, never rename, renumber, delete or edit it beyond
   comments (rule 6). Before that, the databases that can have applied it
   are dev-channel ones, which refuse the changed history and are repaired
   with `ah db repair`, and those of released `agents` builds, which rule 6
   protects with a flatten.
2. **Forward-only.** A schema change is a new migration appended after every
   existing one. The runner refuses to apply a migration whose version is below
   an already-applied version (`is back-dated`), and the pin test refuses such
   a file in the tree, because a lower-numbered file would run against a schema
   newer than the one it was written for on every installation that already
   moved past it. The pin test also compares the tree with the `agents`
   history (`origin/agents` by default, or `AH_MIGRATION_BASELINE_REF`): a
   migration added there below the highest version `agents` already pins in
   its root is refused, so a back-dated file cannot land on `agents` unnoticed.
   The one exception is operator-approved, dated 2026-11-13:
   `20261107000500_spend_ledger` reached `agents` after
   `20261111000100_recording_summaries` had been released, so databases that
   applied the latter first must still gain the spend tables on an in-place
   upgrade. The runner tolerates that one version out of order, because
   `MigrationConfig::back_dated_allowance` lists it
   (`ah_local_db::migrations::BACK_DATED_ALLOWANCE`). The migration is not
   renamed or rewritten (rule 6). The allowance admits nothing else: any other
   back-dated version is still refused with `is back-dated`. Introduced by
   b963761df1e.
   A second exception, decided by agent-upgrades on 2026-11-30:
   `20261128000300_task_request_extensions_key` reached `agents` after
   `20261129000100_session_responsibilities` had been applied to the
   production fleet hub's database (pin 25.3). It is a self-contained rewrite
   of JSON keys that depends on no other migration, so the allowance lists it
   too. Nothing else is admitted.
   Tests: `crates/ah-local-db/tests/migration_back_dated_allowance.rs`.
3. **No back-dating.** The version of a new migration must exceed the maximum
   existing version in its directory, and the maximum in the
   freeze set (rule 7). Use today's date; if two migrations land
   on the same day, increment the sequence.
   The landing queue enforces this against the `agents` it actually lands on:
   a branch that adds a migration not after the newest one there bounces as
   `migration-order`, with the version to move past
   (`scripts/land_queue.py`, `migration_order`).
4. **Both backends move together.** A schema change that affects the shared
   stores gets a SQLite and a PostgreSQL migration with the same version and
   description.
5. **Every migration is pinned.** Adding a migration appends its
   `<normalized sha384>  <repository-relative path>` line to
   `crates/ah-local-db/tests/fixtures/migration_checksums.sha384` (keep each
   directory's entries in version order) and updates
   `MIGRATION_CHECKSUM_MANIFEST_SHA384` in `migration_policy.rs` to the
   manifest's new SHA-384. Any other change to the manifest is a visible,
   reviewed act. The chain and lineage snapshots are pinned in the same
   manifest (by raw bytes; they are not SQL) and are never regenerated.
6. **Frozen in the freeze set (DBISO-AREQ9).** A migration in
   the [freeze set](../specs/Database-Promotion-Gates.md#the-freeze-set) is
   never renumbered, renamed, deleted or edited beyond comments, by anyone,
   except by a registered [flatten](#flattening). Outside it (on branches
   and on `agents`), rewrite migrations freely, recomputing their manifest
   lines (rule 5). The databases that applied the old form are dev-channel
   ones; they refuse the changed history loudly and are repaired with
   `ah db repair`
   ([Local-State-Recovery.md § Repair](../specs/Local-State-Recovery.md#repair)).

   The 2026-11-13 exception under rule 2 (out-of-order application of
   `20261107000500_spend_ledger`) does not relax this rule: that migration's
   SQL stays exactly as it is.
   **While `agents` is a release ref, a rewrite that affects a released
   build ships with a flatten.** If your change renumbers, edits beyond
   comments or deletes a migration that a release tag (`v*`) or a fleet pin
   on `agents` contains, or adds one below such a build's newest version,
   make the same push a registered [flatten](#flattening), so the fleet's
   databases are reset loudly and imported instead of refused
   ([Database-Promotion-Gates.md § Release refs outside the `dev` gates](../specs/Database-Promotion-Gates.md#release-refs-outside-the-dev-gates)).
   The push hook's release-tag check warns when you forget; it cannot see
   untagged fleet pins, so check those yourself. Until the lineage reset is
   on `agents` (the DBISO-M10 push), no flatten can ship, so such a rewrite
   waits for or joins that push.

7. **Landing order is version order (DBISO-AREQ10).** Every migration you
   bring to `dev` or `stable` must be above the maximum version in the
   freeze set. Renumber on your branch when it is not; the `dev` gate's
   [range check](#the-range-check) refuses it otherwise.
8. **Backward compatible within a lineage (DBISO-AREQ8).** Older releases
   keep writing a database that a newer release migrated, so a migration that
   enters the freeze set may only add tables, add nullable or defaulted
   columns, add indexes on new tables or non-unique indexes, add views and
   triggers that reject nothing the previous schema accepted, insert seed
   rows, and backfill a column the same migration adds (an `UPDATE` that sets
   only such columns). Anything else (drop, rename, type or constraint change,
   any other data rewrite) needs a [flatten](#flattening). The `dev` gate's
   [fixture tests](../specs/Database-Promotion-Gates.md#fixture-tests) prove
   it: earlier releases must open and use what your migration produced, and
   every earlier release's data must still be readable.
   The same holds on `agents` between fleet pins, which no gate proves: a
   failed daemon hand-over gives the database back to the previous pin's
   build, which opens it as class `ahead`
   ([Live-Upgrades.md](../specs/Live-Upgrades.md) LU-AREQ7). Down
   migrations are never run for a rollback.
9. **The build embeds what the tree has (DBISO-AREQ11).** `build.rs` of each
   crate that embeds migrations tracks its migration roots, so adding a file
   rebuilds the crate. `ah health` prints the embedded head and set digest;
   compare it with the tree when a database refuses a build you just made.

The hooks of `scripts/hooks/check-migrations-append-only.py` are the only
gates on `agents`, which has no CI. The dev shell installs both stages on
entry, and `just reinstall-pre-commit-hooks` does too; both wrap the hooks so
that a commit or push made outside the dev shell enters it first (see
[How the git hooks are installed](contributors/how-to-fix-pre-commit-issues.md#how-the-git-hooks-are-installed)).
A bare `prek install` installs both stages as well, but its hooks need the dev
shell's PATH.

- `migrations-append-only`, on commit, makes static checks only and needs no
  network: file naming and up/down pairing, no duplicate version in the tree,
  both backends paired, and no change beyond comments to a file that the
  locally known freeze set (`origin/dev` as last fetched) has (it normalizes
  both contents and requires them to be identical) unless the change is a
  registered flatten. It warns when a migration the commit adds is not above
  the freeze set's maximum. Without a local `origin/dev` it makes the static
  checks only.
- `migrations-release-tags`, on push to a release ref, runs the release-tag
  check against the remote's tags (fetched into `refs/ah-migration-hooks/`,
  never over your own tags) and warns, without blocking, about each rewrite
  of a migration contained in a release tag that the push does not ship with
  a flatten (rule 6). Run it by hand with
  `python3 scripts/hooks/check-migrations-append-only.py --release-tags HEAD --remote origin`.

`SKIP` works for both, as for every local hook. Neither affects the `dev`
gate, and there is no way to reset or renumber a frozen migration other than
a flatten.

### The range check

The same script, run as
`check-migrations-append-only.py --range <base>..<head> --target <ref>`,
compares trees instead of a staged diff: files in the target's freeze set
must be unchanged in normalized SQL at `<head>`, and so must their lines in
the checksum manifest (recomputing the manifest in the same change does not
get past it); files outside it must be above its maximum version, unique
across roots that share a store, and within the statement allow-list. It
runs in the required CI gate of every pull request into `dev` (target `dev`, beside the fixture upgrade and
rollback tests) and into `stable` (target `stable`, plus a check that every
migration file is already on `dev`'s tip: a hotfix that needs a migration
lands on `dev` first), and in the merge queue: the `migration-promotion-gate`
job of `.github/workflows/migration-promotion-gate.yml`.
CI invokes the script directly, not
through `prek`, so `SKIP` cannot disable it. Run it locally before opening a
promotion pull request:

```sh
git fetch origin
python3 scripts/hooks/check-migrations-append-only.py \
    --range origin/dev..HEAD --target origin/dev
```

The allow-list accepts new tables, nullable or defaulted added columns,
indexes (unique ones only on new tables), new views, triggers without
`RAISE`, seed inserts, and an `UPDATE` that backfills only columns the same
migration adds (enforced from DBISO-M10; the check refuses it until then);
objects your migrations create may be changed and
dropped freely. The exact list is in the spec. The authoritative description is
[Database-Promotion-Gates.md § The range check](../specs/Database-Promotion-Gates.md#the-range-check).

### Data steps on PostgreSQL

A conversion of existing rows that has to lift FORCE row-level security on a
hosted database does not fit in a migration: a converged hosted database
forces row security on its tenant tables, the owner included, and the
migration login matches none of their policies, so the conversion needs a
`DO` block or an `ALTER TABLE .. NO FORCE`, which the range check refuses.
Such a conversion is a **data step** instead: a function that
`ah_local_db::migrate_postgres_to_current` runs after the PostgreSQL
migrations, on the same connection and under the same advisory lock, before
it returns. That is the product phase of `ah-migrate` on a hosted database and
the migrating open path of a single-tenant PostgreSQL deployment, so no path
returns a migrated database whose step has not run. A data step:

- is idempotent: it selects only rows it has not converted, so every run
  after the first changes nothing;
- runs in one transaction, lifts FORCE only on a table that has it and sets
  it again before the commit (the table lock is held to the commit, so no
  other session sees the relaxed state, and a failure rolls FORCE back too);
- logs how many rows it converted, and its failure fails the migration.

The schema change stays in a migration. The steps, in order:

1. `RecordingGenerations::backfill_postgres`: the sessions marked `imported`
   whose recording generation is still `NULL` take their import's generation
   ([Fleet-Session-Archive.md](../specs/Fleet-Session-Archive.md) §3
   "Session properties"). Migration `20261107000100`, released before this
   step existed, still makes the same conversion in a `DO` block; that block
   stays until the DBISO-M10 flatten (rule 6), and the range check refuses
   it until then.

### Running a development build

A development build never touches the installed release's databases: it
uses `agent-harbor-dev/<checkout>/` beside the release state root (see
[Local-State-Channels.md § State roots](../specs/Local-State-Channels.md#state-roots)).
When you rewrite a migration your dev database already applied, every `ah`
command says the database is not recognized; run `ah db repair` to rebuild
it with its data. To try a build against your real state, set
`AH_SHARE_RELEASE_STATE=1`; the build then does not open any release database
it would have to migrate.
Do not point `AH_HOME` or `AH_DAEMON_DB_PATH` of a development build at
release state to get around this; the store's identity stamp applies the same
sharing rules.

## Checksums

Three places have to agree on what "the meat" of a migration is — the runner
(`ah_db_migrations::normalize_sql` / `checksum`, re-exported by
`ah_local_db::migrations` as `normalize_migration_sql` /
`migration_checksum`), the pin test, and the pre-commit hook (`normalize_sql`
in `scripts/hooks/check-migrations-append-only.py`, a line-for-line port). The
checksum is the SHA-384 of the UTF-8 bytes of the normalized SQL, where
normalization is:

- outside literals, `-- ...` (to end of line) and `/* ... */` (to the **first**
  `*/`) are comments and are removed. Block comments do not nest: PostgreSQL
  nests them, SQLite does not, and the non-nesting rule is the conservative
  choice — whatever PostgreSQL would treat as the tail of a nested comment is
  still treated as meat, whereas the nesting rule would let text SQLite
  executes be edited as if it were a comment. An unterminated `/*` comments out
  the rest of the file (SQLite semantics; PostgreSQL rejects such a file);
- a comment counts as whitespace, and every run of whitespace (space, tab, LF,
  CR, VT, FF) outside literals becomes one space; leading and trailing
  whitespace is dropped. Keyword case, quoting style and the presence or
  absence of a space next to punctuation are all meat;
- string literals (`'...'` with `''`), PostgreSQL escape strings
  (`E'...'`, backslash escapes) and dollar-quoted strings (`$$...$$`,
  `$tag$...$tag$`), and quoted identifiers (`"..."`, `` `...` ``, `[...]`) are
  copied byte for byte, comment markers and whitespace included. A PL/pgSQL
  function body is dollar-quoted, so a comment _inside_ a function body is
  meat: the body is stored in the catalog and changing it changes the
  database;
- an unterminated literal runs to the end of the file.

The corpus `tests/fixtures/sql-normalization/` holds inputs and expected
outputs that both implementations must reproduce byte for byte; the Rust half
of that proof is `normalization_corpus_agrees_with_expected_outputs` in
`crates/ah-db-migrations/tests/sql_normalization_corpus.rs`, the Python half is
`scripts/test_check_migrations_append_only.py`, and the pin test additionally
runs the hook's `--checksum` mode over the real migration files and compares.

### Transition from the 2026-09-21 runner

The runner introduced on 2026-09-21 (commit eba16fe9d5) recorded SQLx's
raw-byte SHA-384 of the genesis file. A database it created is **not** treated
as legacy and is never recreated: when the runner finds a genesis row whose
checksum is the raw-byte hash of the current genesis file, or the raw-byte
hash of the genesis file as committed on 2026-09-21 (pinned in
`GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21`, so the transition survives later
comment edits), it rewrites the row to the normalized checksum once, logs the
rewrite at `warn` level, and continues. Only the genesis version is eligible
— no later migration was ever recorded with a raw-byte checksum — and any
other checksum is refused as modified, exactly as before.

In the shared runner this is data, not code: `ah-local-db` passes a
`TransitionPolicy` with one `RawChecksumTransition { version: GENESIS_VERSION,
raw_checksums_hex: &GENESIS_RAW_BYTE_CHECKSUMS_2026_09_21 }` in its
`MIGRATION_CONFIG`. Other consumers pass `TransitionPolicy::NONE`.

The planned [flatten](#flattening) retires this transition with the lineage it
serves: the two raw-byte checksums become recognized checksums of the retired
genesis `20260921000001`, and a database that carries them is reset like any
other database of that lineage.

## Adding a migration

```sh
# 1. Write both files (and the PostgreSQL pair) with a version above every existing one.
$EDITOR crates/ah-local-db/migrations/20260925000001_add_widgets.up.sql
$EDITOR crates/ah-local-db/migrations/20260925000001_add_widgets.down.sql
$EDITOR crates/ah-local-db/migrations/postgres/20260925000001_add_widgets.up.sql
$EDITOR crates/ah-local-db/migrations/postgres/20260925000001_add_widgets.down.sql

# 2. Pin them (normalized checksums; plain sha384sum would pin the raw bytes).
python3 scripts/hooks/check-migrations-append-only.py --checksum \
    crates/ah-local-db/migrations/20260925000001_add_widgets.*.sql \
    crates/ah-local-db/migrations/postgres/20260925000001_add_widgets.*.sql
#    -> append the lines to crates/ah-local-db/tests/fixtures/migration_checksums.sha384
sha384sum crates/ah-local-db/tests/fixtures/migration_checksums.sha384
#    -> MIGRATION_CHECKSUM_MANIFEST_SHA384 in crates/ah-local-db/tests/migration_policy.rs

# 3. Run the policy suite with a real PostgreSQL.
scripts/with-ephemeral-postgres.sh -- cargo nextest run -p ah-local-db --test migration_policy
```

Write PostgreSQL migrations against `current_schema()` (unqualified names); the
hosted test fixtures relocate the product schema.

## Flattening

☐ Planned (DBISO-M10, decided by the operator on 2026-10-25). A flatten
replaces every migration of `crates/ah-local-db/migrations` and
`crates/ah-local-db/migrations/postgres` with one new genesis, proven
equivalent to the chain it replaces, and records the old genesis as retired
in `crates/ah-local-db/tests/fixtures/retired_geneses.toml`. Every database
created under a retired genesis is then reset automatically on its next open:
the original and its siblings are moved into `quarantine/` and its rows are
imported into a fresh database at the same path
([Local-State-Recovery.md § The lineage reset](../specs/Local-State-Recovery.md#the-lineage-reset)).
It is the only way to rewrite a frozen migration and the only way
to ship a change that is not backward compatible, and each flatten needs an
operator decision (one that ships with a rewrite on `agents` while it is a
release ref cites the operator's standing decision of 2026-10-25 instead and
names the released builds it rewrites). The commit's required contents, the registration the hooks
check, and what is and is not flattened (`ah-notification-routing` and the
platform crates are not) are in
[Database-Promotion-Gates.md § The flatten](../specs/Database-Promotion-Gates.md#the-flatten).

Two invariants keep builds that predate a flatten safe: the tracking table
stays `ah_schema_migrations`, and no post-flatten database has a
`_sqlx_migrations` table. A pre-flatten build therefore sees a post-flatten
database as one of its own generation and refuses it ("previously applied but
is missing") instead of deleting it as legacy. Rollback across a flatten is
not supported (DBISO-AREQ20).

## Legacy databases

Databases migrated by the retired incremental chain still carry SQLx's
`_sqlx_migrations` tracking table (the genesis runner uses
`ah_schema_migrations`). They predate the product's first release and hold no
data anyone needs, so they are **recreated automatically** (the helpers are
`ah_db_migrations::delete_legacy_sqlite_database` and
`ah_db_migrations::recreate_legacy_postgres_database`; `ah-local-db` decides
_when_ to call them):

- **SQLite:** `Database::open` deletes the database file together with its
  `-wal`, `-shm` and `-journal` siblings and recreates it from genesis. It logs
  what it deleted and why at `warn` level. The `.migrate.lock` sibling is kept
  because it is the lock serializing that very operation. This is behaviour
  of builds that predate
  [Local-State-Isolation.md](../specs/Local-State-Isolation.md#lineages-and-flattens)
  (planned): builds that implement it never delete a database. To them a
  chain-era database is `retired`, like one of a retired genesis, and is
  reset with quarantine and import instead.
- **PostgreSQL:** the open paths and `ah-migrate run --phase full-current`
  connect to the maintenance database, terminate the other sessions of the
  target, `DROP DATABASE .. WITH (FORCE)` and `CREATE DATABASE` it with the
  same owner, encoding and locale, then apply genesis. When the migration role
  may not do that, the error prints the exact statements a superuser must run.
  `connect_existing_postgres` (the runtime role) refuses a legacy database
  instead of serving from it. Under the planned lineage reset the migrator
  renames a retired database instead of dropping it.

Detection is conservative: a database is legacy if it has a configured legacy
tracking table (`_sqlx_migrations`), or all of the consumer's product marker
tables (`sessions`, `tasks` for `ah-local-db`) without any tracking table.
A database that already has the consumer's tracking table is never recreated;
one that has both tracking tables is refused rather than guessed at. A
database with only foreign tables (another consumer's, or platform-owned) is
treated as empty — which is also why a consumer sharing a database must list
only tables _it_ owns as product markers.

The in-place hosted upgrade machinery this replaced — the tenants→orgs schema
expansion, the pre-rebrand→`agentharborfs` column bridge, checksum-rewrite
manifests for edited migrations, and the `legacy-signed-context` /
`schema-only-expansion` phases of `ah-migrate` — was deleted with the chain.
