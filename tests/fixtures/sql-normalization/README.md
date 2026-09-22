# SQL normalization corpus

Shared test corpus for the two implementations of migration SQL normalization,
which must agree byte for byte:

- `ah_db_migrations::normalize_sql` (`crates/ah-db-migrations/src/normalize.rs`,
  re-exported as `ah_local_db::migrations::normalize_migration_sql`), used by
  the shared runner to compute the checksum recorded in each consumer's
  tracking table and by the pin test
  `crates/ah-local-db/tests/migration_policy.rs`;
- `normalize_sql` in `scripts/hooks/check-migrations-append-only.py`, used by
  the `migrations-append-only` pre-commit hook to decide whether an edit to a
  committed migration is comment-only.

Each `<case>.sql` is an input; `<case>.expected` holds its normalized form
followed by exactly one newline (normalized output never ends in whitespace,
so the trailing newline is unambiguous). `crlf.crlf.sql` and its expected file
are stored with CRLF bytes (`-text` in `.gitattributes`), because CRLF handling
is what they test. The rules themselves are documented on
`normalize_sql` and in `docs/Database-Migrations.md`.

When adding a case, write the input, derive the expected output, and review
it by hand against the rules; both
`crates/ah-db-migrations/tests/sql_normalization_corpus.rs`
(`normalization_corpus_agrees_with_expected_outputs`) and
`scripts/test_check_migrations_append_only.py` run every case.
