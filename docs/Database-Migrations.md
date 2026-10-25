# Database Migrations

This document is the policy for the schema migrations of the product databases
managed by `ah-local-db` (SQLite for local single-user installations,
PostgreSQL for hosted deployments) and by `ah-notification-routing` (SQLite,
same file as the daemon database). It is enforced by
`crates/ah-local-db/tests/migration_policy.rs`, the
`migrations-append-only` pre-commit hook, and the same script's range check
and the fixture tests in the required gate of every pull request into `dev`;
read them when changing anything under a migration directory.

The product requirements these rules exist for are in
[Local-State-Isolation.md](../specs/Local-State-Isolation.md): a released
build must always open its own state, whatever other build ran on the machine
(DBISO-AREQ1). Release builds are built only from commits on `dev` and
`stable`, so the rules below that protect release databases bind from the
moment a migration reaches `dev` (DBISO-AREQ9). On `agents` and on branches a
migration may still be rewritten. The gates themselves are specified in
[Database-Promotion-Gates.md](../specs/Database-Promotion-Gates.md). What a
build does when it meets a database it does not recognize (a loud refusal, an
explicit `ah state repair`, import) is defined in Local-State-Isolation.md,
not here.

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
catalog on every run and compares it line by line.

## Rules

1. **The meat of a migration is immutable once it is on `dev`; its comments
   are not.** The runner records the checksum of a migration's _normalized_ SQL
   when it applies it and refuses to open a database whose file no longer
   normalizes to the same text (`was previously applied but has been
modified`). Changing a statement, keyword, literal or identifier of a
   migration therefore breaks every database that already applied it;
   rewording, adding or removing `--`/`/* */` comments, or reformatting
   whitespace between tokens, does not and is always allowed. Once a migration
   is on `dev`, never rename, renumber, delete or edit it beyond comments
   (rule 6). Before that, the only databases that can have applied it are
   integration- and dev-channel ones, which refuse the changed history and are
   repaired with `ah state repair`.
2. **Forward-only.** A schema change is a new migration appended after every
   existing one. The runner refuses to apply a migration whose version is below
   an already-applied version (`is back-dated`), and the pin test refuses such
   a file in the tree, because a lower-numbered file would run against a schema
   newer than the one it was written for on every installation that already
   moved past it. There is no exception list.
3. **No back-dating.** The version of a new migration must exceed the maximum
   existing version in its directory, and, by the time it is promoted, the
   maximum on `dev`'s tip (rule 7). Use today's date; if two migrations land
   on the same day, increment the sequence.
4. **Both backends move together.** A schema change that affects the shared
   stores gets a SQLite and a PostgreSQL migration with the same version and
   description.
5. **Every migration is pinned.** Adding a migration appends its
   `<normalized sha384>  <repository-relative path>` line to
   `crates/ah-local-db/tests/fixtures/migration_checksums.sha384` (keep each
   directory's entries in version order) and updates
   `MIGRATION_CHECKSUM_MANIFEST_SHA384` in `migration_policy.rs` to the
   manifest's new SHA-384. Any other change to the manifest is a visible,
   reviewed act. The two chain snapshots are pinned in the same manifest (by
   raw bytes; they are not SQL) and are never regenerated.
6. **Frozen from `dev` on (DBISO-AREQ9).** A migration present on `dev`'s
   tip (and therefore on `stable` and in release tags) is never renumbered,
   renamed, deleted or edited beyond comments, by anyone, for any reason. On
   `agents` and on branches, rewrite migrations freely, recomputing their
   manifest lines (rule 5): renumber, squash, fix a statement or delete one
   that has not reached `dev`. The databases that applied the old form are
   integration- and dev-channel ones; they refuse the changed history loudly
   and are repaired with `ah state repair`
   ([Local-State-Recovery.md § Repair](../specs/Local-State-Recovery.md#repair)).
7. **Promotion order is version order (DBISO-AREQ10).** Every migration a
   promotion adds must be above the maximum version on `dev`'s tip. Renumber
   on `agents` or on the promotion branch when it is not; the
   [range check](#the-range-check) in the `dev` gate refuses it otherwise.
   One such migration is on `agents` today, and when it may be renumbered is
   in [Database-Promotion-Gates.md § The first promotion](../specs/Database-Promotion-Gates.md#the-first-promotion).
8. **Backward compatible within a schema epoch (DBISO-AREQ8).** Older
   releases keep writing a database that a newer release migrated, so a
   migration that reaches `dev` may only add tables, add nullable or defaulted columns, add
   indexes on new tables or non-unique indexes, add views and triggers that
   reject nothing the previous schema accepted, and insert seed rows. Anything
   else (drop, rename, type or constraint change, data rewrite) starts a new
   [schema epoch](../specs/Local-State-Isolation.md#schema-epochs): a new
   migration directory with its own genesis and new database file names. The
   `dev` gate's [fixture tests](../specs/Database-Promotion-Gates.md#fixture-tests)
   prove it: earlier releases must open and use what your migration produced,
   and every earlier release's data must still be readable.
9. **The build embeds what the tree has (DBISO-AREQ11).** `build.rs` of each
   crate that embeds migrations tracks its migration roots, so adding a file
   rebuilds the crate. `ah health` prints the embedded head and set digest;
   compare it with the tree when a database refuses a build you just made.

The pre-commit hook `migrations-append-only`
(`scripts/hooks/check-migrations-append-only.py`) is the only gate on
`agents`, which has no CI. It makes static checks only and needs no network:
file naming and up/down pairing, no duplicate version in the tree, both
backends paired, and no change beyond comments to a file that the locally
known `origin/dev` already has (it normalizes both contents and requires them
to be identical). It warns when an added version is not above `origin/dev`'s
maximum. `SKIP` works for it, as for every local hook. It does not affect the
`dev` gate, and there is no supported way to reset or renumber a migration
that is on `dev`: a schema reset is a new epoch.

### The range check

The same script, run as
`check-migrations-append-only.py --range <base>..<head> --target <ref>`,
compares trees instead of a staged diff: files present at the target tip must
be unchanged in normalized SQL at `<head>`, and so must their lines in the
checksum manifest (recomputing the manifest in the same change does not get
past it); files the target tip does not have must be above its maximum
version, unique across roots that share a store, and within the epoch's
statement allow-list. It runs in the required CI gate of every pull request
into `dev` (target `dev`, beside the fixture upgrade and rollback tests) and
into `stable` (target `stable`, plus a check that every migration file is
already on `dev`'s tip: a hotfix that needs a migration lands on `dev` first).
CI invokes the script directly, not
through `prek`, so `SKIP` cannot disable it. The authoritative description is
[Database-Promotion-Gates.md § The range check](../specs/Database-Promotion-Gates.md#the-range-check).

### Running a development build

A development build never touches the installed release's databases: it
uses `agent-harbor-dev/<checkout>/` beside the release state root (see
[Local-State-Isolation.md § State roots](../specs/Local-State-Isolation.md#state-roots)).
When you rewrite a migration your dev database already applied, every `ah`
command says the database is not recognized; run `ah state repair` to rebuild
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
  [Local-State-Isolation.md](../specs/Local-State-Isolation.md#database-files)
  (planned): builds that implement it never delete or recreate a database by
  themselves. To them a pre-genesis database is an `unstamped` file: refused
  at a store's location until `ah state repair`, and readable as an import
  source.
- **PostgreSQL:** the open paths and `ah-migrate run --phase full-current`
  connect to the maintenance database, terminate the other sessions of the
  target, `DROP DATABASE .. WITH (FORCE)` and `CREATE DATABASE` it with the
  same owner, encoding and locale, then apply genesis. When the migration role
  may not do that, the error prints the exact statements a superuser must run.
  `connect_existing_postgres` (the runtime role) refuses a legacy database
  instead of serving from it.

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
