#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

case "${CARGO_TARGET_DIR:-}" in
"") TARGET_ROOT="$REPO_ROOT/target" ;;
/* | [A-Za-z]:[/\\]*) TARGET_ROOT="$CARGO_TARGET_DIR" ;;
*) TARGET_ROOT="$REPO_ROOT/$CARGO_TARGET_DIR" ;;
esac

PLAYWRIGHT_CLI="$REPO_ROOT/node_modules/playwright/cli.js"

# The breakage triage stack (specs/Breakage-Ingestion-API.md, milestone BI6):
# `ah-breakage-ingest serve-ingest` and `serve-triage` over a throwaway
# Postgres, and the separate admin-plane artifact (webui/admin) whose dev
# server routes /operator/v1/breakage/* to the triage process, as the
# deployment's front proxy does on the admin origin. The service is a crate of
# the commercial platform workspace, so the stack exists only when the
# platform submodule is checked out; without it this harness runs exactly as
# before.
BREAKAGE_STACK=0
BREAKAGE_TEST_ENV=()
if [ -d "$REPO_ROOT/platform/crates/ah-breakage-ingest" ]; then
  BREAKAGE_STACK=1
fi

# Postgres: run this whole harness inside scripts/with-ephemeral-postgres.sh,
# which creates a fresh loopback cluster with trust authentication, exports a
# superuser DATABASE_URL, and tears the cluster down when we exit. We re-exec
# before taking any lock or starting any server, so the cluster outlives every
# process started below. The superuser URL is moved into a private variable
# and DATABASE_URL is unset, so no other server or test inherits it.
if [ "$BREAKAGE_STACK" -eq 1 ] && [ -z "${AH_E2E_BREAKAGE_PG_WRAPPED:-}" ]; then
  export AH_E2E_BREAKAGE_PG_WRAPPED=1
  AH_EPHEMERAL_PG_DB=breakage_e2e AH_EPHEMERAL_PG_MAX_CONNECTIONS=64 \
    exec bash "$REPO_ROOT/scripts/with-ephemeral-postgres.sh" -- \
    bash "$SCRIPT_DIR/start-servers.sh" "$@"
fi
BREAKAGE_PG_SUPERUSER_URL=""
if [ "$BREAKAGE_STACK" -eq 1 ]; then
  BREAKAGE_PG_SUPERUSER_URL="${DATABASE_URL:-}"
  unset DATABASE_URL
fi

# Cleanup function for graceful exit
WEBUI_BUILD_LOCK="$REPO_ROOT/scripts/webui-build-lock.sh"
WEBUI_BUILD_LOCK_HELD=0
WEBUI_BUILD_LOCK_OWNER="webui-test-e2e (pid $$)"
WEBUI_BUILD_LOCK_OWNER_FILE="$REPO_ROOT/webui/app/.webui-build.lock/owner"
TEST_RUN_DIR=""

# shellcheck disable=SC2329 # Invoked indirectly by the EXIT-trap cleanup.
stop_server() {
  local pid="${1:-}"

  if [ -z "$pid" ]; then
    return
  fi
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
}

# The SSR sidecar (a subshell running yarn, which runs vinxi) leads a process
# group of its own; this file records that group's ID and its leader's start
# time, so the next run in this checkout can stop a sidecar a crashed run left
# behind, and nothing else. Nothing here kills by name, command-line pattern
# or port: those used to reach every other checkout's dev server too
# (fixed in 08d8c70d2cc).
SSR_GROUP_RECORD="$SCRIPT_DIR/.tmp/ssr-sidecar.pgid"

# The start time of PID $1 (empty once it has exited).
start_time_of() {
  # `ps` pads the column; squeeze it so a value read back from a file (where
  # `read` trims it) compares equal.
  ps -o lstart= -p "$1" 2>/dev/null | awk '{$1 = $1; print}' || true
}

# Stop the process group PGID $1 (SIGTERM, then SIGKILL after 5 s) if its
# leader still has start time $2, i.e. it is still the group this harness
# started and not a PID reused since.
stop_group() {
  local pgid="${1:-}" started="${2:-}"

  case "$pgid" in
  '' | *[!0-9]*) return ;;
  esac
  [ -n "$started" ] && [ "$(start_time_of "$pgid")" = "$started" ] || return 0
  kill -TERM -- "-$pgid" 2>/dev/null || true
  for _ in $(seq 1 50); do
    [ "$(start_time_of "$pgid")" = "$started" ] || break
    sleep 0.1
  done
  # A group ID is not reused while any process is in the group, so the group
  # is signalled only while it still has members.
  if kill -0 -- "-$pgid" 2>/dev/null; then
    kill -KILL -- "-$pgid" 2>/dev/null || true
  fi
}

# Stop the SSR sidecar group the record names (this run's, or a crashed earlier
# run's in this checkout), then forget it.
stop_recorded_ssr_group() {
  local pgid started

  [ -f "$SSR_GROUP_RECORD" ] || return 0
  read -r pgid started <"$SSR_GROUP_RECORD" || true
  stop_group "$pgid" "$started"
  rm -f -- "$SSR_GROUP_RECORD"
}

# shellcheck disable=SC2329 # Registered as the EXIT trap below.
cleanup() {
  local status=$?

  trap - EXIT
  set +e
  echo "Cleaning up servers..."
  stop_recorded_ssr_group
  stop_server "${SSR_PID:-}"
  stop_server "${MOCK_API_PID:-}"
  stop_server "${ADMIN_API_PID:-}"
  stop_server "${ADMIN_PLANE_PID:-}"
  stop_server "${BREAKAGE_TRIAGE_PID:-}"
  stop_server "${BREAKAGE_INGEST_PID:-}"
  # Release the WebUI build lock only after the dev server is gone, so a waiting
  # `just electron-build-webui` never swaps sources under a live dev server.
  if [ "$WEBUI_BUILD_LOCK_HELD" -eq 1 ]; then
    if [ "$(cat "$WEBUI_BUILD_LOCK_OWNER_FILE" 2>/dev/null || true)" = "$WEBUI_BUILD_LOCK_OWNER" ]; then
      bash "$WEBUI_BUILD_LOCK" release || true
    else
      echo "WARNING: refusing to release a WebUI build lock no longer owned by this harness." >&2
    fi
    WEBUI_BUILD_LOCK_HELD=0
  fi
  if [ -n "$TEST_RUN_DIR" ]; then
    echo "Server log files preserved at: $TEST_RUN_DIR"
    ls -la "$TEST_RUN_DIR"/*.log 2>/dev/null || echo "No server log files found"
  fi
  exit "$status"
}
trap cleanup EXIT

# The harness uses paths relative to webui/e2e-tests below. Normalize the
# starting directory so direct invocations are as reliable as the Just recipe.
cd "$SCRIPT_DIR"

# Take the checkout-scoped WebUI build lock for the lifetime of the dev server.
#
# `vinxi dev` rebuilds `webui/app/.vinxi/build/client` on startup (deleting it
# first), and it hot-reloads from `webui/app/src` — both of which a concurrent
# `build-csr.sh` mutates. Holding the lock here is what lets `just webui-test-e2e`
# and `just electron-test-integration` run at the same time without either
# corrupting the other. See scripts/webui-build-lock.sh.
bash "$WEBUI_BUILD_LOCK" acquire "$WEBUI_BUILD_LOCK_OWNER"
WEBUI_BUILD_LOCK_HELD=1

# Create timestamp for this test run.
# Keep server logs outside Playwright's test-results tree because Playwright
# may delete that directory at startup.
TEST_RUN_TIMESTAMP=$(date +"%Y-%m-%dT%H-%M-%S")
export TEST_RUN_TIMESTAMP
TEST_RUN_DIR="$(pwd)/.tmp/e2e-server-logs/test-run-${TEST_RUN_TIMESTAMP}"
export TEST_RUN_DIR
mkdir -p "$TEST_RUN_DIR"
echo "DEBUG: Directory created, exists=$(test -d "$TEST_RUN_DIR" && echo yes || echo no)"

# Stop the SSR sidecar a crashed earlier run in this checkout left behind, by
# the process group it recorded. Another checkout's servers are not this run's
# to stop: if one holds port 3002, vinxi selects another port (detected below),
# and the mock REST API binds port 0.
stop_recorded_ssr_group

# Start Rust mock server on a dynamically allocated ephemeral port.
#
# Binding to 127.0.0.1:0 lets the OS pick a free port, which avoids colliding
# with a real `ah server` that another worktree/session may be running on the
# old hard-coded 3001 (the collision used to make the mock fail to bind and
# hundreds of /__mock__/* calls 404 against the foreign server). The mock
# announces its bound port on stdout via PORT_ANNOUNCEMENT_PREFIX; we scan the
# log for it below.
echo "Starting Rust mock REST API server (dynamic port)..."
# Go up to repo root (from webui/e2e-tests -> repo root is ../..)
cd ../..
MOCK_SERVER_BIN="$TARGET_ROOT/debug/mock_server"
if [ ! -x "$MOCK_SERVER_BIN" ] && [ -x "${MOCK_SERVER_BIN}.exe" ]; then
  MOCK_SERVER_BIN="${MOCK_SERVER_BIN}.exe"
fi
# Account limits on the hub view (Account-Limits-Dashboard AL41): the mock
# daemon relays its account limits reads to the hub a file names, as a
# daemon relays to the hub its configuration names. The file does not exist
# until a spec starts a hub (a second mock_server, from the binary exported
# below) and writes it (webui/e2e-tests/test-helpers/account-limits-hub.ts);
# until then the daemon has no hub (`local_only`), as before.
ACCOUNT_LIMITS_HUB_CONFIG="$TEST_RUN_DIR/account-limits-hub.json"
rm -f "$ACCOUNT_LIMITS_HUB_CONFIG"
# The mock is the real hub code, and the hub writes into its configuration
# directory (paired voice endpoints go to `$AH_HOME/voice-endpoints.toml`,
# else `~/.config/agent-harbor/`). Give it a home of this run's own, so no
# spec can write into the developer's configuration. Specs read where it is
# from AH_E2E_MOCK_AH_HOME.
MOCK_HOME="$TEST_RUN_DIR/mock-home"
mkdir -p "$MOCK_HOME/ah-home" "$MOCK_HOME/config"
chmod 700 "$MOCK_HOME"
export AH_E2E_MOCK_AH_HOME="$MOCK_HOME/ah-home"
# The mock stores user preferences like the real server (a JSON file). Keep that file in this
# run's directory: without it a spec that writes a preference (the Show real cost choice,
# WPAR-AREQ1) would overwrite the developer's own ~/.config/agent-harbor/preferences.json.
AH_USER_PREFERENCES_PATH="$TEST_RUN_DIR/user-preferences.json" \
  HOME="$MOCK_HOME" \
  AH_HOME="$AH_E2E_MOCK_AH_HOME" \
  XDG_CONFIG_HOME="$MOCK_HOME/config" \
  "$MOCK_SERVER_BIN" \
  --bind 127.0.0.1:0 \
  --cors \
  --log-level info \
  --no-default-scenarios \
  --account-limits-hub-config "$ACCOUNT_LIMITS_HUB_CONFIG" \
  >"$TEST_RUN_DIR/mock-api-server.log" 2>&1 &
MOCK_API_PID=$!
cd webui/e2e-tests
echo "Started mock REST API server (PID: $MOCK_API_PID)"
echo "DEBUG: Mock log file exists=$(test -f "$TEST_RUN_DIR/mock-api-server.log" && echo yes || echo no)"

# Discover the actual port the mock bound to by scanning its log for the
# announcement line printed by ah-rest-server:
#   [ah-rest-server] Server listening on port <N>
# (kept in sync with PORT_ANNOUNCEMENT_PREFIX in crates/ah-rest-server/src/server.rs)
PORT_ANNOUNCEMENT_PREFIX="[ah-rest-server] Server listening on port "
MOCK_API_PORT=""
# On a heavily loaded host the server can need longer than the defaults; set
# AH_MOCK_API_WAIT_SECONDS to wait longer, here and for the readiness probe below.
MOCK_API_WAIT_SECONDS="${AH_MOCK_API_WAIT_SECONDS:-30}"
case "$MOCK_API_WAIT_SECONDS" in
*[!0-9]* | 0*)
  echo "ERROR: AH_MOCK_API_WAIT_SECONDS must be a positive whole number of seconds, not '$MOCK_API_WAIT_SECONDS'." >&2
  exit 1
  ;;
esac
for _ in $(seq 1 "$MOCK_API_WAIT_SECONDS"); do
  # If the mock process we launched has already exited (e.g. it failed to bind),
  # stop immediately rather than waiting for an announcement that will never come.
  if ! kill -0 "$MOCK_API_PID" 2>/dev/null; then
    break
  fi
  MOCK_API_PORT="$(sed -nE 's@^\[ah-rest-server\] Server listening on port ([0-9]+).*@\1@p' "$TEST_RUN_DIR/mock-api-server.log" | tail -1 || true)"
  if [ -n "$MOCK_API_PORT" ]; then
    break
  fi
  sleep 1
done
if [ -z "$MOCK_API_PORT" ]; then
  echo "ERROR: mock server did not announce its port." >&2
  if ! kill -0 "$MOCK_API_PID" 2>/dev/null; then
    echo "ERROR: the mock_server process exited before announcing a port." >&2
  else
    echo "ERROR: the mock_server process is alive but did not print '$PORT_ANNOUNCEMENT_PREFIX<N>' within ${MOCK_API_WAIT_SECONDS}s (AH_MOCK_API_WAIT_SECONDS)." >&2
  fi
  echo "--- mock-api-server.log ---" >&2
  tail -20 "$TEST_RUN_DIR/mock-api-server.log" >&2 2>/dev/null || true
  exit 1
fi

# Export the discovered URL so the SSR sidecar, the Playwright fixture, and the
# spec files all target the same dynamically allocated mock.
export MOCK_API_PORT
export MOCK_API_BASE_URL="http://localhost:${MOCK_API_PORT}"
# The SSR sidecar resolves its upstream REST API from API_SERVER_URL
# (see webui/app/src/lib/api-target.ts).
export API_SERVER_URL="$MOCK_API_BASE_URL"
echo "Mock REST API server bound on port $MOCK_API_PORT (MOCK_API_BASE_URL=$MOCK_API_BASE_URL)"
# AL41: what the hub-view spec needs to start a hub and hand it to the daemon
# (MOCK_SERVER_BIN is absolute, as TARGET_ROOT is).
export AH_E2E_MOCK_SERVER_BIN="$MOCK_SERVER_BIN"
export AH_E2E_ACCOUNT_LIMITS_HUB_CONFIG="$ACCOUNT_LIMITS_HUB_CONFIG"

# Wait for the mock API server to be ready.
#
# Probe a Mock Control endpoint (/__mock__/*), NOT /api/v1/sessions:
# /__mock__/* only exists on our mock, so a 200 confirms our process (not some
# foreign server) is answering on the discovered port. /__mock__/requests
# requires an org_id query param (it 400s without one), so we pass a probe
# org to elicit a clean 200.
MOCK_READY=""
MOCK_READY_WAIT_SECONDS="${AH_MOCK_API_WAIT_SECONDS:-10}"
for _ in $(seq 1 "$MOCK_READY_WAIT_SECONDS"); do
  if ! kill -0 "$MOCK_API_PID" 2>/dev/null; then
    break
  fi
  if curl -s -o /dev/null -w "%{http_code}" "$MOCK_API_BASE_URL/__mock__/requests?org_id=__readiness_probe__" 2>/dev/null | grep -qE "200|405"; then
    MOCK_READY=1
    echo "Mock REST API server ready!"
    break
  fi
  sleep 1
done
if [ -z "$MOCK_READY" ]; then
  echo "ERROR: mock server did not become ready on $MOCK_API_BASE_URL." >&2
  if ! kill -0 "$MOCK_API_PID" 2>/dev/null; then
    echo "ERROR: the mock_server process exited after announcing port $MOCK_API_PORT." >&2
  else
    echo "ERROR: port $MOCK_API_PORT did not answer /__mock__ within ${MOCK_READY_WAIT_SECONDS}s (AH_MOCK_API_WAIT_SECONDS), or it is not our mock." >&2
  fi
  echo "--- mock-api-server.log ---" >&2
  tail -20 "$TEST_RUN_DIR/mock-api-server.log" >&2 2>/dev/null || true
  exit 1
fi

# -----------------------------------------------------------------------------
# Start the admin + tenant-portal backend (platform/crates/ah-admin-api).
#
# This is a SECOND backend, disjoint from the mock REST API above: it serves
# /admin/* (tenant CRUD, quotas, API keys, usage, audit logs) and /portal/*
# (the tenant self-service surface), which the mock server does not implement.
# Without it the admin/portal XHRs fall through to the SolidStart dev server,
# where those paths are PAGE routes, and the client gets SSR HTML instead of
# JSON. app.config.ts proxies both prefixes to ADMIN_API_SERVER_URL, exported
# below.
#
# Port: like the mock, it binds 127.0.0.1:0 and announces the OS-assigned port
# on stdout (PORT_ANNOUNCEMENT_PREFIX in platform/crates/ah-admin-api/src/lib.rs). Never
# hard-code a port here — see
# docs/contributors/how-to-solve-test-concurrency-issues.md.
#
# Database: a throwaway SQLite file inside this run's log directory. Migrations
# run automatically on open (Database::open), and a fresh file per run is what
# makes the seeded fixtures below deterministic. The path is expressed relative
# to the repo root because the server is spawned from there, which keeps it
# valid under Git Bash on Windows (an MSYS absolute path like /d/... would be
# resolved by the Windows binary against the current drive root).
ADMIN_API_DB_REL="webui/e2e-tests/.tmp/e2e-server-logs/test-run-${TEST_RUN_TIMESTAMP}/admin-api.db"
export ADMIN_API_BEARER_TOKEN="e2e-admin-bearer-token"

echo "Starting admin/portal API server (dynamic port)..."
cd ../..
ADMIN_API_BIN="$TARGET_ROOT/debug/ah-admin-api"
if [ ! -x "$ADMIN_API_BIN" ] && [ -x "${ADMIN_API_BIN}.exe" ]; then
  ADMIN_API_BIN="${ADMIN_API_BIN}.exe"
fi
if [ ! -x "$ADMIN_API_BIN" ]; then
  echo "ERROR: $TARGET_ROOT/debug/ah-admin-api[.exe] is missing." >&2
  # NOT `cargo build -p ah-admin-api`: the crate is a member of the commercial
  # platform workspace, so a bare `-p` from the product root does not resolve
  # it. `just webui-build-mock` passes the right manifest and target directory.
  echo "       Build it first: just webui-build-mock" >&2
  exit 1
fi
"$ADMIN_API_BIN" \
  --bind 127.0.0.1 \
  --port 0 \
  --database-url "sqlite:${ADMIN_API_DB_REL}" \
  --admin-bearer-tokens "$ADMIN_API_BEARER_TOKEN" \
  --portal-accept-api-keys \
  >"$TEST_RUN_DIR/admin-api-server.log" 2>&1 &
ADMIN_API_PID=$!
cd webui/e2e-tests
echo "Started admin/portal API server (PID: $ADMIN_API_PID)"

# Discover the bound port from the announcement line:
#   [ah-admin-api] Server listening on port <N>
# (kept in sync with PORT_ANNOUNCEMENT_PREFIX in platform/crates/ah-admin-api/src/lib.rs)
ADMIN_API_PORT_ANNOUNCEMENT_PREFIX="[ah-admin-api] Server listening on port "
ADMIN_API_PORT=""
for _ in {1..30}; do
  if ! kill -0 "$ADMIN_API_PID" 2>/dev/null; then
    break
  fi
  ADMIN_API_PORT="$(sed -nE 's@^\[ah-admin-api\] Server listening on port ([0-9]+).*@\1@p' "$TEST_RUN_DIR/admin-api-server.log" | tail -1 || true)"
  if [ -n "$ADMIN_API_PORT" ]; then
    break
  fi
  sleep 1
done
if [ -z "$ADMIN_API_PORT" ]; then
  echo "ERROR: admin/portal API server did not announce its port." >&2
  if ! kill -0 "$ADMIN_API_PID" 2>/dev/null; then
    echo "ERROR: the ah-admin-api process exited before announcing a port." >&2
  else
    echo "ERROR: the ah-admin-api process is alive but never printed '$ADMIN_API_PORT_ANNOUNCEMENT_PREFIX<N>'." >&2
  fi
  echo "--- admin-api-server.log ---" >&2
  tail -20 "$TEST_RUN_DIR/admin-api-server.log" >&2 2>/dev/null || true
  exit 1
fi

export ADMIN_API_PORT
export ADMIN_API_BASE_URL="http://127.0.0.1:${ADMIN_API_PORT}"
# app.config.ts resolves the /admin and /portal proxy targets from this.
export ADMIN_API_SERVER_URL="$ADMIN_API_BASE_URL"
echo "Admin/portal API server bound on port $ADMIN_API_PORT (ADMIN_API_BASE_URL=$ADMIN_API_BASE_URL)"

# Wait for readiness on the server's own /healthz.
ADMIN_API_READY=""
for _ in {1..15}; do
  if ! kill -0 "$ADMIN_API_PID" 2>/dev/null; then
    break
  fi
  if curl -s -o /dev/null -w "%{http_code}" "$ADMIN_API_BASE_URL/healthz" 2>/dev/null | grep -q "200"; then
    ADMIN_API_READY=1
    echo "Admin/portal API server ready!"
    break
  fi
  sleep 1
done
if [ -z "$ADMIN_API_READY" ]; then
  echo "ERROR: admin/portal API server did not become ready on $ADMIN_API_BASE_URL." >&2
  echo "--- admin-api-server.log ---" >&2
  tail -20 "$TEST_RUN_DIR/admin-api-server.log" >&2 2>/dev/null || true
  exit 1
fi

# Seed the fixtures the admin/portal specs operate on (tenants, quotas, and the
# tenant API key that doubles as the portal session credential). The seeder
# talks to the real admin API, and prints the resulting ids for us to export.
echo "Seeding admin/portal fixtures..."
SEED_ENV="$(ADMIN_API_BASE_URL="$ADMIN_API_BASE_URL" ADMIN_API_BEARER_TOKEN="$ADMIN_API_BEARER_TOKEN" node seed-admin-api.mjs)" || {
  echo "ERROR: failed to seed admin/portal fixtures." >&2
  exit 1
}
eval "$SEED_ENV"
export AH_E2E_ADMIN_API_KEYS_TENANT_ID AH_E2E_ADMIN_QUOTAS_TENANT_ID AH_E2E_PORTAL_TENANT_ID
export PORTAL_API_SERVER_TOKEN
echo "Seeded admin fixtures: api-keys tenant=$AH_E2E_ADMIN_API_KEYS_TENANT_ID quotas tenant=$AH_E2E_ADMIN_QUOTAS_TENANT_ID portal tenant=$AH_E2E_PORTAL_TENANT_ID"

# -----------------------------------------------------------------------------
# The breakage triage stack (specs/Breakage-Ingestion-API.md § Running the
# service, § WebUI page; milestone BI6), when the platform submodule is present.
#
#   - `ah-breakage-ingest migrate` applies the service's migrations to the
#     ephemeral database as the superuser (the genesis migration creates the
#     `breakage_ingest` and `breakage_triage` logins; the cluster trusts
#     loopback connections, so they need no password).
#   - `serve-ingest` is the PUBLIC ingest process: it must hold neither the
#     platform JWT secret nor the triage login (it refuses to start when either
#     is in its environment), so it is started with both removed.
#   - `serve-triage` is the INTERNAL operator process, with the triage login
#     and a JWT secret generated for this run. The admin breakage spec mints
#     operator tokens under the same secret, passed to the Playwright run
#     alone (never exported to the other servers) under a name the services
#     never read; nothing else holds it.
#   - The groups are seeded through the real ingest routes
#     (seed-breakage-ingest.mjs), never with SQL.
#   - The admin-plane artifact's Vite dev server serves /admin/* and routes
#     /operator/v1/breakage/* to serve-triage (webui/admin/vite.config.ts,
#     BREAKAGE_TRIAGE_SERVER_URL), as the deployment's front proxy does on the
#     admin origin.
#
# Ports: the services take a listen address, not port 0, so a loopback port
# that was free a moment ago is picked for each (the approach
# scripts/with-ephemeral-postgres.sh takes for its own port).
# -----------------------------------------------------------------------------

# A loopback TCP port that was free a moment ago.
free_loopback_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}

# Wait until `curl` of $2 answers an HTTP status matching the regex $3, while
# the process $1 is alive; give up after $4 seconds.
wait_for_http() {
  local pid="$1" url="$2" expected="$3" seconds="$4" code=""
  for _ in $(seq 1 "$seconds"); do
    if ! kill -0 "$pid" 2>/dev/null; then
      return 1
    fi
    code="$(curl -s -o /dev/null -w "%{http_code}" -H "Accept: text/html" "$url" 2>/dev/null || true)"
    if printf '%s' "$code" | grep -Eq "^(${expected})$"; then
      return 0
    fi
    sleep 1
  done
  return 1
}

if [ "$BREAKAGE_STACK" -eq 1 ]; then
  if [ -z "$BREAKAGE_PG_SUPERUSER_URL" ]; then
    echo "ERROR: no ephemeral Postgres for the breakage stack (DATABASE_URL unset after re-exec)." >&2
    exit 1
  fi
  BREAKAGE_BIN="$TARGET_ROOT/debug/ah-breakage-ingest"
  if [ ! -x "$BREAKAGE_BIN" ] && [ -x "${BREAKAGE_BIN}.exe" ]; then
    BREAKAGE_BIN="${BREAKAGE_BIN}.exe"
  fi
  if [ ! -x "$BREAKAGE_BIN" ]; then
    echo "ERROR: $TARGET_ROOT/debug/ah-breakage-ingest[.exe] is missing." >&2
    echo "       Build it first: just webui-build-mock" >&2
    exit 1
  fi

  # The database URLs of the two service logins on the ephemeral cluster.
  BREAKAGE_PG_HOSTPORT_DB="${BREAKAGE_PG_SUPERUSER_URL#postgres://*@}"
  BREAKAGE_INGEST_DB_URL="postgres://breakage_ingest@${BREAKAGE_PG_HOSTPORT_DB}"
  BREAKAGE_TRIAGE_DB_URL="postgres://breakage_triage@${BREAKAGE_PG_HOSTPORT_DB}"

  echo "Migrating the breakage database..."
  if ! BREAKAGE_MIGRATE_DATABASE_URL="$BREAKAGE_PG_SUPERUSER_URL" "$BREAKAGE_BIN" migrate \
    >"$TEST_RUN_DIR/breakage-migrate.log" 2>&1; then
    echo "ERROR: ah-breakage-ingest migrate failed." >&2
    tail -20 "$TEST_RUN_DIR/breakage-migrate.log" >&2 2>/dev/null || true
    exit 1
  fi

  # A fresh platform JWT secret and issuer for this run only (64 hex digits:
  # 256 bits, above serve-triage's 32-byte floor).
  BREAKAGE_JWT_SECRET="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
  BREAKAGE_JWT_ISSUER="https://platform.e2e.example.test"

  BREAKAGE_INGEST_PORT="$(free_loopback_port)"
  echo "Starting breakage ingest (serve-ingest) on 127.0.0.1:$BREAKAGE_INGEST_PORT..."
  (
    unset AH_JWT_SECRET AH_JWT_ISSUER BREAKAGE_TRIAGE_DATABASE_URL
    export BREAKAGE_INGEST_LISTEN="127.0.0.1:$BREAKAGE_INGEST_PORT"
    export BREAKAGE_INGEST_DATABASE_URL="$BREAKAGE_INGEST_DB_URL"
    exec "$BREAKAGE_BIN" serve-ingest
  ) >"$TEST_RUN_DIR/breakage-ingest.log" 2>&1 &
  BREAKAGE_INGEST_PID=$!

  BREAKAGE_TRIAGE_PORT="$(free_loopback_port)"
  echo "Starting breakage triage (serve-triage) on 127.0.0.1:$BREAKAGE_TRIAGE_PORT..."
  (
    unset BREAKAGE_INGEST_DATABASE_URL
    export BREAKAGE_TRIAGE_LISTEN="127.0.0.1:$BREAKAGE_TRIAGE_PORT"
    export BREAKAGE_TRIAGE_DATABASE_URL="$BREAKAGE_TRIAGE_DB_URL"
    export AH_JWT_SECRET="$BREAKAGE_JWT_SECRET"
    export AH_JWT_ISSUER="$BREAKAGE_JWT_ISSUER"
    exec "$BREAKAGE_BIN" serve-triage
  ) >"$TEST_RUN_DIR/breakage-triage.log" 2>&1 &
  BREAKAGE_TRIAGE_PID=$!

  BREAKAGE_INGEST_BASE_URL="http://127.0.0.1:${BREAKAGE_INGEST_PORT}"
  BREAKAGE_TRIAGE_BASE_URL="http://127.0.0.1:${BREAKAGE_TRIAGE_PORT}"
  # Readiness. The ingest router answers an unknown path with its own 404
  # problem; the triage router serves /metrics without a credential (it reads
  # the database, so a 200 also proves the triage login connects).
  if ! wait_for_http "$BREAKAGE_INGEST_PID" "$BREAKAGE_INGEST_BASE_URL/readiness-probe" "404" 30; then
    echo "ERROR: breakage serve-ingest did not become ready on $BREAKAGE_INGEST_BASE_URL." >&2
    tail -20 "$TEST_RUN_DIR/breakage-ingest.log" >&2 2>/dev/null || true
    exit 1
  fi
  if ! wait_for_http "$BREAKAGE_TRIAGE_PID" "$BREAKAGE_TRIAGE_BASE_URL/metrics" "200" 30; then
    echo "ERROR: breakage serve-triage did not become ready on $BREAKAGE_TRIAGE_BASE_URL." >&2
    tail -20 "$TEST_RUN_DIR/breakage-triage.log" >&2 2>/dev/null || true
    exit 1
  fi
  echo "Breakage ingest and triage ready."

  echo "Seeding breakage groups through the ingest routes..."
  BREAKAGE_SEED_ENV="$(BREAKAGE_INGEST_BASE_URL="$BREAKAGE_INGEST_BASE_URL" node seed-breakage-ingest.mjs)" || {
    echo "ERROR: failed to seed the breakage groups." >&2
    exit 1
  }
  eval "$BREAKAGE_SEED_ENV"
  export AH_E2E_BREAKAGE_SEEDED_GROUPS

  # The admin-plane artifact on its own origin (Vite dev server, run directly
  # with node so its PID is the server's), routing the triage prefix.
  ADMIN_PLANE_PORT="$(free_loopback_port)"
  echo "Starting the admin-plane artifact on 127.0.0.1:$ADMIN_PLANE_PORT..."
  (
    cd "$REPO_ROOT/webui/admin"
    export BREAKAGE_TRIAGE_SERVER_URL="$BREAKAGE_TRIAGE_BASE_URL"
    exec node "$REPO_ROOT/node_modules/vite/bin/vite.js" \
      --host 127.0.0.1 --port "$ADMIN_PLANE_PORT" --strictPort
  ) >"$TEST_RUN_DIR/admin-plane.log" 2>&1 &
  ADMIN_PLANE_PID=$!
  ADMIN_PLANE_URL="http://127.0.0.1:${ADMIN_PLANE_PORT}"
  if ! wait_for_http "$ADMIN_PLANE_PID" "$ADMIN_PLANE_URL/admin/breakage" "200" 60; then
    echo "ERROR: the admin-plane dev server did not become ready on $ADMIN_PLANE_URL." >&2
    tail -40 "$TEST_RUN_DIR/admin-plane.log" >&2 2>/dev/null || true
    exit 1
  fi
  # The path rule: an unauthenticated list request through the admin origin
  # must reach the triage process and be refused there (401), not be served
  # by Vite.
  if ! wait_for_http "$ADMIN_PLANE_PID" "$ADMIN_PLANE_URL/operator/v1/breakage/groups" "401" 10; then
    echo "ERROR: $ADMIN_PLANE_URL does not route /operator/v1/breakage/* to serve-triage." >&2
    tail -40 "$TEST_RUN_DIR/admin-plane.log" >&2 2>/dev/null || true
    exit 1
  fi
  # Warm Vite's on-demand transform of the admin entry and the platform pages.
  curl -s -o /dev/null --max-time 120 "$ADMIN_PLANE_URL/src/entry-admin.tsx" || true
  echo "Admin-plane artifact ready at $ADMIN_PLANE_URL (triage routed to $BREAKAGE_TRIAGE_BASE_URL)."

  export AH_E2E_ADMIN_PLANE_URL="$ADMIN_PLANE_URL"
  export AH_E2E_BREAKAGE_TRIAGE_URL="$BREAKAGE_TRIAGE_BASE_URL"
  # The run's JWT secret is NOT exported here: every server started below
  # (the SSR sidecar, ...) would inherit it. It is handed to the Playwright
  # run alone, through BREAKAGE_TEST_ENV at the `yarn test` line.
  BREAKAGE_TEST_ENV=(
    "AH_E2E_BREAKAGE_JWT_SECRET=$BREAKAGE_JWT_SECRET"
    "AH_E2E_BREAKAGE_JWT_ISSUER=$BREAKAGE_JWT_ISSUER"
  )
fi

# Start SSR sidecar (port 3002) with quiet mode
# Note: `yarn dev` handles building automatically, no need for separate build step
# Job control (set -m) puts it in a process group of its own (PGID = SSR_PID),
# which the cleanup stops as a whole. Under job control a background job keeps
# the terminal as its stdin, and vinxi (Vite) puts a TTY stdin in raw mode for
# its key shortcuts, which stops a background group with SIGTTOU: stdin is
# /dev/null, as it is for a background job without job control.
set -m
(
  # Export PORT to ensure it's available to all child processes
  export PORT=3002
  echo "Starting SSR server..."
  QUIET_MODE=true yarn workspace ah-webui-ssr-sidecar run dev
) </dev/null >"$TEST_RUN_DIR/ssr-server.log" 2>&1 &
SSR_PID=$!
set +m
mkdir -p "$(dirname "$SSR_GROUP_RECORD")"
printf '%s %s\n' "$SSR_PID" "$(start_time_of "$SSR_PID")" >"$SSR_GROUP_RECORD"
echo "Started SSR server (PID: $SSR_PID)"

# Detect the actual SSR URL from vinxi output. A pre-existing process may
# occupy 3002 and vinxi can auto-select a different port. Vinxi decorates this
# URL with ANSI CSI colour/underline sequences even when stdout is redirected,
# including between the colon, port digits, and trailing slash. Strip those
# control sequences before extracting the URL; otherwise a healthy alternate
# port is silently missed.
SSR_BASE_URL=""
for _ in $(seq 1 "${AH_SSR_WAIT_SECONDS:-120}"); do
  SSR_BASE_URL="$(
    LC_ALL=C sed $'s/\033\\[[0-?]*[ -\/]*[@-~]//g' "$TEST_RUN_DIR/ssr-server.log" |
      sed -nE 's@.*(http://localhost:[0-9]+/).*@\1@p' |
      tail -1 || true
  )"
  if [ -n "$SSR_BASE_URL" ]; then
    break
  fi
  if ! kill -0 "$SSR_PID" 2>/dev/null; then
    break
  fi
  sleep 1
done
if [ -z "$SSR_BASE_URL" ]; then
  echo "ERROR: SSR server did not announce a usable local URL." >&2
  if ! kill -0 "$SSR_PID" 2>/dev/null; then
    echo "ERROR: the SSR process exited before announcing its URL." >&2
  else
    echo "ERROR: the SSR process is alive but its output contains no http://localhost:<port>/ URL." >&2
  fi
  echo "--- ssr-server.log ---" >&2
  tail -100 "$TEST_RUN_DIR/ssr-server.log" >&2 2>/dev/null || true
  exit 1
fi

# Wait for SSR server to be ready with HTTP check.
# Dev server build + startup takes ~15-30s, so allow 60s total.
echo "Waiting for SSR server to be ready at $SSR_BASE_URL..."
for _ in {1..60}; do
  if curl -s -o /dev/null -w "%{http_code}" "$SSR_BASE_URL" | grep -q "200\|301\|302"; then
    echo "SSR server ready!"
    break
  fi
  sleep 1
done

# Verify server is actually responding to HTTP requests
if ! curl -s -o /dev/null -w "%{http_code}" "$SSR_BASE_URL" | grep -q "200\|301\|302"; then
  echo "Timeout: SSR server not ready"
  echo "SSR server logs:"
  tail -100 "$TEST_RUN_DIR/ssr-server.log" || echo "No SSR server logs available"
  exit 1
fi

export BASE_URL="${SSR_BASE_URL%/}"
echo "Using BASE_URL=$BASE_URL"

# Pre-warm the vinxi route compiler. The dev server uses lazy JIT
# transformation per-route; the FIRST hit to any deep route can take
# 40+ seconds while esbuild+babel pipeline through the admin/portal
# subtree. Without pre-warming, the first Playwright test on a deep
# route times out (the 30s default) and only the second/third retry
# passes. Pre-warming during server startup means tests get a
# consistent warm baseline.
echo "Pre-warming admin/portal route subtrees..."
for warm_url in \
  "$BASE_URL/" \
  "$BASE_URL/admin/tenants/warmup/api-keys" \
  "$BASE_URL/admin/tenants/warmup/quotas" \
  "$BASE_URL/portal" \
  "$BASE_URL/portal/api-keys"; do
  # `Accept: text/html` matters: the dev server proxies /admin and /portal to
  # the admin API for XHR-shaped requests and only serves the SolidStart page
  # for document requests (see the proxy `bypass` in webui/app/app.config.ts).
  # A bare curl looks like an XHR and would warm nothing.
  curl -s -o /dev/null --max-time 120 -H "Accept: text/html" "$warm_url" || true
done
echo "Pre-warm complete."

# Run tests (we're already in webui/e2e-tests after line 40)

# Ensure test results directories exist for reporters
echo "Creating test-results/logs directory..."
mkdir -p test-results/logs
echo "Directory created."

# Export test run directory for reporters to access
export TEST_RUN_DIR="$TEST_RUN_DIR"

# Playwright browsers: Use Nix-provided browsers if available, otherwise fall back to local
# The Nix flake sets PLAYWRIGHT_BROWSERS_PATH and PLAYWRIGHT_CHROMIUM_EXECUTABLE
# If these are not set (e.g., running outside Nix shell), use local browsers
PLAYWRIGHT_BROWSERS_PATH_IS_MANAGED=0
if [ -z "${PLAYWRIGHT_BROWSERS_PATH:-}" ]; then
  PLAYWRIGHT_BROWSERS_PATH="$(pwd)/browsers"
  export PLAYWRIGHT_BROWSERS_PATH
  echo "⚠️  Warning: PLAYWRIGHT_BROWSERS_PATH not set - using local browsers"
  echo "   For reproducible tests, run inside Nix dev shell (direnv allow)"
else
  # Nix store paths (and other read-only configured bundles) must never be
  # passed to `playwright install`: its __dirlock write fails with EROFS and can
  # mask the actual test result. A writable configured directory remains a
  # supported local cache and may be populated below.
  case "$PLAYWRIGHT_BROWSERS_PATH" in
  /nix/store/*) PLAYWRIGHT_BROWSERS_PATH_IS_MANAGED=1 ;;
  esac
  if [ -d "$PLAYWRIGHT_BROWSERS_PATH" ] && [ ! -w "$PLAYWRIGHT_BROWSERS_PATH" ]; then
    PLAYWRIGHT_BROWSERS_PATH_IS_MANAGED=1
  fi
fi

# Handle environment variable naming differences between Nix flake versions
# Some Nix flakes set PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH instead of PLAYWRIGHT_CHROMIUM_EXECUTABLE
if [ -z "${PLAYWRIGHT_CHROMIUM_EXECUTABLE:-}" ] && [ -n "${PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH:-}" ]; then
  export PLAYWRIGHT_CHROMIUM_EXECUTABLE="${PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH}"
  echo "ℹ️  Set PLAYWRIGHT_CHROMIUM_EXECUTABLE from PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH"
fi

# Dynamically detect the chromium executable if not already set correctly.
# On macOS, we do NOT set PLAYWRIGHT_CHROMIUM_EXECUTABLE because the full
# "Google Chrome for Testing" binary crashes with SIGBUS on Apple Silicon.
# Instead, we let Playwright use chrome-headless-shell from PLAYWRIGHT_BROWSERS_PATH,
# which is the default for headless mode since Playwright 1.49+.
# See: https://github.com/microsoft/playwright/issues/33566
if [ "$(uname)" = "Darwin" ]; then
  # On macOS 26+ (Tahoe) ARM64, ALL Chromium binaries (full Chrome AND headless
  # shell) crash with SIGBUS when rendering complex SolidJS pages. Firefox works
  # correctly. Set PLAYWRIGHT_FIREFOX_EXECUTABLE so the config can use Firefox
  # as the browser for all browser-based test projects on macOS.
  FIREFOX_DIR=$(find "$PLAYWRIGHT_BROWSERS_PATH" -mindepth 2 -maxdepth 2 -type d -path '*/firefox-*/firefox' -print -quit 2>/dev/null)
  if [ -n "$FIREFOX_DIR" ] && [ -d "$FIREFOX_DIR/Nightly.app" ]; then
    export PLAYWRIGHT_FIREFOX_EXECUTABLE="$FIREFOX_DIR/Nightly.app/Contents/MacOS/firefox"
    export PLAYWRIGHT_USE_FIREFOX=1
    echo "ℹ️  macOS: using Firefox at $PLAYWRIGHT_FIREFOX_EXECUTABLE (Chromium crashes with SIGBUS)"
  else
    echo "⚠️  macOS: Firefox not found in PLAYWRIGHT_BROWSERS_PATH, Chromium tests may crash"
  fi
  unset PLAYWRIGHT_CHROMIUM_EXECUTABLE
  unset PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH
fi

find_chromium_dir() {
  local candidate

  for candidate in "${PLAYWRIGHT_BROWSERS_PATH}"/chromium-*; do
    [ -d "$candidate" ] || continue
    case "$(basename "$candidate")" in
    *headless*) continue ;;
    esac
    printf '%s\n' "$candidate"
    return
  done
  return 0
}

if [ -n "${PLAYWRIGHT_BROWSERS_PATH:-}" ] && [ -z "${PLAYWRIGHT_CHROMIUM_EXECUTABLE:-}" ]; then
  # On Linux, auto-detect the chromium executable
  CHROMIUM_DIR="$(find_chromium_dir)"
  if [ -z "$CHROMIUM_DIR" ]; then
    if [ "$PLAYWRIGHT_BROWSERS_PATH_IS_MANAGED" -eq 1 ]; then
      echo "ERROR: configured read-only Playwright browser bundle contains no Chromium; refusing to modify $PLAYWRIGHT_BROWSERS_PATH" >&2
      exit 1
    fi
    echo "ℹ️  No local Playwright Chromium found. Installing Chromium into $PLAYWRIGHT_BROWSERS_PATH..."
    node "$PLAYWRIGHT_CLI" install chromium
    CHROMIUM_DIR="$(find_chromium_dir)"
  fi
  if [ -n "$CHROMIUM_DIR" ]; then
    if [ -x "$CHROMIUM_DIR/chrome-linux64/chrome" ]; then
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$CHROMIUM_DIR/chrome-linux64/chrome"
      echo "ℹ️  Auto-detected PLAYWRIGHT_CHROMIUM_EXECUTABLE: $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
    elif [ -x "$CHROMIUM_DIR/chrome-linux/chrome" ]; then
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$CHROMIUM_DIR/chrome-linux/chrome"
      echo "ℹ️  Auto-detected PLAYWRIGHT_CHROMIUM_EXECUTABLE: $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
    elif [ -x "$CHROMIUM_DIR/chrome-win/chrome.exe" ]; then
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$CHROMIUM_DIR/chrome-win/chrome.exe"
      echo "ℹ️  Auto-detected PLAYWRIGHT_CHROMIUM_EXECUTABLE: $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
    elif [ -x "$CHROMIUM_DIR/chrome-win64/chrome.exe" ]; then
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$CHROMIUM_DIR/chrome-win64/chrome.exe"
      echo "ℹ️  Auto-detected PLAYWRIGHT_CHROMIUM_EXECUTABLE: $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
    fi
  fi
fi

echo "🧪 Running tests... (server logs captured to $TEST_RUN_DIR)"
echo "   📄 View server logs: cat $TEST_RUN_DIR/*.log"
echo ""

# Run tests and capture exit code
# Note: We disable set -e temporarily to capture the exit code
set +e
# BREAKAGE_TEST_ENV (possibly empty) carries the breakage operator-token
# secret into the Playwright run only; see the breakage stack above.
env ${BREAKAGE_TEST_ENV[@]+"${BREAKAGE_TEST_ENV[@]}"} yarn test "$@"
TEST_EXIT_CODE=$?
set -e

if [ $TEST_EXIT_CODE -ne 0 ]; then
  echo ""
  echo "⚠️  yarn test exited with code $TEST_EXIT_CODE"
fi

# Exit with the test exit code (cleanup happens via trap)
exit $TEST_EXIT_CODE
