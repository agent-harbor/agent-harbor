#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Prepare the worktree's development PostgreSQL for a REAL-HOSTED
# `ah-rest-server` boot: run the one-shot hosted migration, then provision the
# one serving login no migration creates.
#
#   just hosted-local-bootstrap      # (starts the dev services first)
#   scripts/hosted-local-bootstrap.sh
#
# Idempotent: every step below is a converge, so re-running it on an already
# prepared database is a no-op. Running it on a database `ah-migrate` has never
# touched is the from-nothing path.
#
# ---------------------------------------------------------------------------
# WHY A BOOTSTRAP IS NEEDED AT ALL
# ---------------------------------------------------------------------------
#
# `process-compose.dev.yaml` stands up PostgreSQL and creates the
# `agent_harbor` database. It does NOT migrate it: its `postgres-migrate`
# process runs `psql -c "SELECT 1"` and says so in a comment ("the migrations
# are run automatically when the app connects"). For the single-user/OSS
# surface that is true. For the real-hosted surface it is not: that path is
# serving-only by construction. `PreparedHostedServingParams` cannot carry a
# migration URL (platform/crates/ah-platform-api/src/hosted_boot.rs:224-230),
# `boot_prepared_hosted_serving_cell` "performs only connections, read-only
# catalog safety checks, composition, and sweeper spawning", and the serving
# process is additionally forbidden from even SEEING a migration credential
# (`is_forbidden_hosted_serving_database_environment_name`). So the schema,
# the forced-RLS layer and the four platform roles must exist BEFORE the server
# starts, and something other than the server has to put them there.
#
# That something is the one-shot migrator. Note the two names: the PACKAGE is
# `ah-migrate-hosted` and its BINARY is `ah-migrate`, so the invocation below is
# `-p ah-migrate-hosted --bin ah-migrate`. It is the only crate that names both
# the product's `ah-migrate` sequencing library and the commercial
# `PlatformHostedMigrator` that satisfies it
# (platform/crates/ah-migrate-hosted/src/main.rs:11-17), which is why it lives
# in the `platform/` workspace and is reached with `--manifest-path`.
#
# ---------------------------------------------------------------------------
# WHAT THE MIGRATION CREATES, AND THE ONE THING IT DOES NOT
# ---------------------------------------------------------------------------
#
# `run_migration` (crates/ah-migrate/src/lib.rs:249) runs the product migration,
# then the platform catalog, then converges the product-owned policies. Between
# them they create:
#
#   ah_crypto schema + pgcrypto + ah_crypto_executor
#                           platform/crates/ah-platform-api/src/schema/crypto.sql,
#                           reached from `run_postgres_rls_layer_in`
#   ah_schema_owner         NOLOGIN  rls.sql:69
#   ah_request              LOGIN    rls.sql:72, :90
#   ah_worker               LOGIN    rls.sql:75, :91
#   ah_maintenance          NOLOGIN  rls.sql:81, :93
#   ah_session_delivery_worker  LOGIN, member of ah_worker WITH SET
#                           `product_login_role_sql`, crates/ah-migrate/src/lib.rs:968
#
# `ah_maintenance` is deliberately NOLOGIN -- it is the audited cross-tenant
# role, and nothing may authenticate AS it. The serving process still needs a
# maintenance pool, so `AH_MAINTENANCE_DATABASE_URL` must name a separate,
# unprivileged login that is a member of `ah_maintenance` with the SET option.
# No migration creates that login: in production it is the deployment's job
# (the NixOS VM test does it at
# nix/nixos-modules/tests/ah-access-point-test.nix:84-110, and
# `test_support::prepare_maintenance_login` does it for the Rust fixtures).
# Here it is this script's last step.
#
# ---------------------------------------------------------------------------
# WHY THE SUPERUSER IS THE MIGRATION PRINCIPAL HERE
# ---------------------------------------------------------------------------
#
# A production deployment migrates as a restricted CREATEROLE application
# principal, which is why `crypto.sql` and `rls.sql` are written to converge
# without superuser where they can. The worktree cluster is `initdb --auth=trust`
# with exactly one role -- the bootstrap superuser named after the invoking OS
# user -- so there is no restricted principal to use and creating one would be
# modelling a boundary this bring-up does not have. The DIFFERENCE is worth
# knowing: a `crypto.sql` ACL drift that a production principal would refuse
# with 42501 is silently repaired here, so this bootstrap cannot stand in for
# the NixOS VM test's privilege assertions.

set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"

# shellcheck source=scripts/hosted-local-env.sh
source scripts/hosted-local-env.sh

echo "hosted-local-bootstrap: preparing ${AH_DEV_PGHOST}:${AH_DEV_PGPORT}/agent_harbor"

# ---------------------------------------------------------------------------
# 1. The cluster has to be up. Fail here with a usable message rather than
#    letting the migrator fail on a connection refusal twelve layers down.
# ---------------------------------------------------------------------------
if ! pg_isready -h "$AH_DEV_PGHOST" -p "$AH_DEV_PGPORT" -q; then
  echo "hosted-local-bootstrap: no PostgreSQL at ${AH_DEV_PGHOST}:${AH_DEV_PGPORT}." >&2
  echo "  Start it with: just dev-services-start" >&2
  exit 1
fi

# `psql` is given the connection by flags rather than by PG* environment
# variables, because `scripts/hosted-local-env.sh` scrubbed those -- see its
# header for why that scrub is a precondition of the serving boot rather than
# hygiene.
psql_admin() {
  psql -h "$AH_DEV_PGHOST" -p "$AH_DEV_PGPORT" -U "$AH_HOSTED_LOCAL_SUPERUSER" \
    -d agent_harbor -v ON_ERROR_STOP=1 -XAtq "$@"
}

if ! psql_admin -c 'SELECT 1' >/dev/null; then
  echo "hosted-local-bootstrap: cannot connect to agent_harbor as ${AH_HOSTED_LOCAL_SUPERUSER}." >&2
  echo "  'just dev-services-start' creates the database; check 'just dev-services-logs'." >&2
  exit 1
fi

# ---------------------------------------------------------------------------
# 2. The one-shot migration.
# ---------------------------------------------------------------------------
# `AH_MIGRATION_DATABASE_URL` is set for THIS COMMAND ONLY, via `env`. Exporting
# it into the shell would poison every later `ah-rest-server` launch from the
# same shell: the name matches the forbidden `*DATABASE_URL` rule and a
# real-hosted boot refuses outright when it is visible. The migrator reads it
# from its own environment (`MIGRATION_DATABASE_URL_ENV`,
# crates/ah-migrate/src/lib.rs:23) and `MigrationConfig::from_lookup` resolves
# it there.
#
# `--phase full-current` is the only phase; `ah-migrate` deliberately has no
# default (`MigrationPhase`, crates/ah-migrate/src/lib.rs:88-113), so the phase
# is an explicit statement at every call site.
echo "hosted-local-bootstrap: running the one-shot hosted migration (ah-migrate-hosted)"
env \
  AH_MIGRATION_DATABASE_URL="$AH_HOSTED_LOCAL_MIGRATION_DSN" \
  AH_ORG_CONTEXT_HMAC_KEY="$AH_ORG_CONTEXT_HMAC_KEY" \
  CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 \
  cargo run --manifest-path platform/Cargo.toml -p ah-migrate-hosted \
  --bin ah-migrate -- run --phase full-current

# ---------------------------------------------------------------------------
# 3. The maintenance login the migration does not create.
# ---------------------------------------------------------------------------
# `GRANT ... WITH INHERIT FALSE, SET TRUE` is the shape the boot requires:
# `open_pool_as_role` issues `SET ROLE ah_maintenance` on every connection
# (so SET must be granted), while the login itself must hold none of the
# maintenance role's authority passively (so INHERIT must not be), and
# `assert_connected_principal_safe_in` then checks BOTH `session_user`
# (ah_maintenance_login) and `current_user` (ah_maintenance).
#
# NOSUPERUSER/NOBYPASSRLS/NOCREATEDB/NOCREATEROLE are not decoration: the boot's
# principal assertion refuses a login carrying any of them, because a
# BYPASSRLS maintenance pool would make forced RLS advisory.
echo "hosted-local-bootstrap: converging ah_maintenance_login"
psql_admin <<'SQL' >/dev/null
DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'ah_maintenance_login') THEN
    CREATE ROLE ah_maintenance_login
      LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
  END IF;
END
$$;
GRANT ah_maintenance TO ah_maintenance_login WITH ADMIN FALSE, INHERIT FALSE, SET TRUE;
GRANT CONNECT, TEMPORARY ON DATABASE agent_harbor
  TO ah_request, ah_session_delivery_worker, ah_maintenance_login;
SQL

# ---------------------------------------------------------------------------
# 4. Report the three logins back, as evidence rather than as a claim.
# ---------------------------------------------------------------------------
# A bootstrap that printed "done" would be the artefact this milestone's Phase A
# exists to refuse. Each row below is read out of `pg_roles` after the fact, and
# a missing role prints as an empty cell instead of being skipped.
echo "hosted-local-bootstrap: serving logins now present:"
psql_admin -c "
  SELECT format('  %-28s login=%s super=%s bypassrls=%s',
                expected.rolname,
                COALESCE(actual.rolcanlogin::text, 'ABSENT'),
                COALESCE(actual.rolsuper::text, '-'),
                COALESCE(actual.rolbypassrls::text, '-'))
  FROM (VALUES ('ah_request'), ('ah_session_delivery_worker'), ('ah_maintenance_login'),
               ('ah_worker'), ('ah_maintenance'), ('ah_schema_owner'))
       AS expected(rolname)
  LEFT JOIN pg_catalog.pg_roles actual USING (rolname)
  ORDER BY 1"

missing="$(psql_admin -c "
  SELECT string_agg(expected.rolname, ' ')
  FROM (VALUES ('ah_request'), ('ah_session_delivery_worker'), ('ah_maintenance_login'))
       AS expected(rolname)
  LEFT JOIN pg_catalog.pg_roles actual USING (rolname)
  WHERE actual.rolname IS NULL OR NOT actual.rolcanlogin")"
if [ -n "$missing" ]; then
  echo "hosted-local-bootstrap: FAILED -- these serving logins are absent or cannot log in: $missing" >&2
  exit 1
fi

echo "hosted-local-bootstrap: ready. Next: just start-rest-server-hosted-local"
