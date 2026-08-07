#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stand up a throwaway, forced-RLS-capable PostgreSQL cluster, export a
# superuser `DATABASE_URL` pointing at a fresh database inside it, run the
# command passed as arguments, then tear the whole cluster down.
#
# Why a *superuser* URL: the durable-HA (`ah-local-db`) and the commercial
# platform (`ah-platform-api`, `ah-auth`, `ah-billing`,
# `ah-platform-access-point`) `*_pg` test corpora create their own per-test
# isolated schemas + roles on the fly (see `PgNames::with_suffix` +
# `run_postgres_migrations_in`, which emit `CREATE ROLE` / `CREATE SCHEMA` /
# `ALTER TABLE ... FORCE ROW LEVEL SECURITY` from `rls.sql`) and then `SET ROLE`
# to a NOSUPERUSER role to prove RLS is actually enforced. They therefore need a
# bootstrap connection with `SUPERUSER`/`CREATEROLE` rights, not the four base
# roles pre-created — the migrations create those themselves. The only thing CI
# must provide is a reachable superuser Postgres + a database to migrate into.
#
# This deliberately uses the `postgres` binary from the repo's Nix dev shell
# (the same toolchain `just`/`cargo`/`nextest` come from) so the job needs no
# Docker daemon on the self-hosted NixOS runners. It mirrors how the M5/M8
# NixOS VM checks run the HA gates against a real Postgres, and how the
# `*_pg.status.md` notes describe "postgres:16 on its own fresh DB".
#
# Usage:
#   scripts/with-ephemeral-postgres.sh -- <command> [args...]
#
# Environment knobs (optional):
#   AH_EPHEMERAL_PG_PORT   TCP port to bind (default: 0 → auto-pick a free port)
#   AH_EPHEMERAL_PG_DB     database name to create + migrate into (default: ah_ci)
#   AH_EPHEMERAL_PG_MAX_CONNECTIONS
#                          server connection slots (default: 512). See the
#                          rationale at the pg_ctl call below — the default of
#                          100 is far too low for nextest's per-CPU parallelism
#                          multiplied by sqlx's per-test pools.
#
# The command is invoked with DATABASE_URL set to the fresh database. Any extra
# environment the command needs (e.g. AH_TEST_RESOURCE_GUARD=1) should be set by
# the caller.

set -euo pipefail

# ---- argument parsing ------------------------------------------------------
if [[ "${1:-}" == "--" ]]; then
  shift
fi
if [[ $# -eq 0 ]]; then
  echo "usage: $0 -- <command> [args...]" >&2
  exit 2
fi

# ---- locate the postgres tooling ------------------------------------------
for bin in initdb pg_ctl createdb psql; do
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "ERROR: '$bin' not found on PATH. Run this inside the Nix dev shell" >&2
    echo "       (e.g. 'nix develop --command scripts/with-ephemeral-postgres.sh ...')." >&2
    exit 1
  fi
done

PORT="${AH_EPHEMERAL_PG_PORT:-0}"
DBNAME="${AH_EPHEMERAL_PG_DB:-ah_ci}"

# Pick a free ephemeral TCP port when none is pinned. We bind+close a socket via
# python (always present in the dev shell) to discover an unused port.
if [[ "$PORT" == "0" ]]; then
  PORT="$(
    python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
  )"
fi

# ---- create a throwaway data directory ------------------------------------
PGDATA="$(mktemp -d -t ah-ci-pg.XXXXXX)"
# Windows Postgres has no Unix-domain sockets, so `-k <dir>`
# (unix_socket_directories) makes the postmaster die at startup with
# "could not create lock file ...". Everything here already connects over TCP
# (`-h 127.0.0.1`), so the socket directory is simply omitted there.
case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN*) SOCKETDIR="" ;;
*) SOCKETDIR="$(mktemp -d -t ah-ci-pg-sock.XXXXXX)" ;;
esac

cleanup() {
  # Best-effort stop; ignore errors so a failed test still tears the cluster down.
  pg_ctl -D "$PGDATA" -m immediate stop >/dev/null 2>&1 || true
  rm -rf "$PGDATA" >/dev/null 2>&1 || true
  [[ -n "$SOCKETDIR" ]] && rm -rf "$SOCKETDIR" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

echo "[ephemeral-pg] initdb in $PGDATA (port $PORT, db $DBNAME)"
# Trust local connections so the test harness connects as the bootstrap
# superuser with no password. The cluster is bound to loopback only and lives
# only for the duration of this command, so trust auth is safe here.
initdb -D "$PGDATA" \
  --username=postgres \
  --auth-local=trust \
  --auth-host=trust \
  --encoding=UTF8 \
  --no-locale >/dev/null

# Start bound to loopback + the private socket dir; small, CI-appropriate config.
#
# max_connections is raised well above Postgres's default of 100 because the
# `*_pg` corpora are run by nextest, which defaults to one test process per CPU,
# and each test builds its OWN sqlx pool (sqlx's default max_connections is 10).
# On a 32-core host that is up to 320 concurrent connections against a 100-slot
# server, and the overflow surfaces as `PoolTimedOut` after sqlx's 30s acquire
# timeout — i.e. as ~30s "slow" test FAILURES scattered across whichever suites
# happened to race, not as an obvious "too many clients" error. That reads like
# product flakiness and has bitten every `*_pg` target (test-platform,
# test-platform-pg, test-durable-ha-pg) proportionally to the host's core count,
# which is why it shows up locally more than on smaller CI runners.
#
# 512 covers the worst case with headroom. Idle Postgres backends are cheap
# (~2MB each here, and this cluster runs fsync=off for the life of one command),
# and over-provisioning a throwaway cluster is far cheaper than debugging
# phantom failures. Override with AH_EPHEMERAL_PG_MAX_CONNECTIONS if a host
# needs something different.
PG_MAX_CONNECTIONS="${AH_EPHEMERAL_PG_MAX_CONNECTIONS:-512}"
pg_sock_opt=""
[[ -n "$SOCKETDIR" ]] && pg_sock_opt="-k $SOCKETDIR"
pg_ctl -D "$PGDATA" -w -o "-p $PORT $pg_sock_opt -c listen_addresses=127.0.0.1 -c max_connections=$PG_MAX_CONNECTIONS -c fsync=off -c full_page_writes=off -c synchronous_commit=off" start

# Create the database the tests migrate into.
createdb -h 127.0.0.1 -p "$PORT" -U postgres "$DBNAME"

# Forced-RLS sanity: confirm the bootstrap role is a superuser so the per-test
# CREATE ROLE / FORCE ROW LEVEL SECURITY migrations can run. Fail loudly (do not
# silently skip) if not — a misconfigured CI Postgres must fail the gate.
is_super="$(psql -h 127.0.0.1 -p "$PORT" -U postgres -d "$DBNAME" -tAc "SELECT current_setting('is_superuser')")"
if [[ "$is_super" != "on" ]]; then
  echo "ERROR: bootstrap role is not a superuser (is_superuser=$is_super); the" >&2
  echo "       forced-RLS *_pg migrations need SUPERUSER/CREATEROLE." >&2
  exit 1
fi

export DATABASE_URL="postgres://postgres@127.0.0.1:$PORT/$DBNAME"
echo "[ephemeral-pg] DATABASE_URL=$DATABASE_URL"
echo "[ephemeral-pg] running: $*"

# Run the requested command; its exit status becomes ours (cleanup runs on EXIT).
"$@"
