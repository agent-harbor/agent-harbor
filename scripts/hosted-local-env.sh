#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The environment a LOCAL real-hosted `ah-rest-server` boot needs, for
# `configs/rest-server-hosted-local.toml`.
#
#   source scripts/hosted-local-env.sh
#
# This script is SOURCED, never executed: its whole product is exported
# variables. It is the single place that knows which variables the real-hosted
# boot requires, which of them are secret, and which must be ABSENT.
#
# ---------------------------------------------------------------------------
# WHY THE SECRETS ARE NOT IN THE TREE, AND NOT IN `.env` EITHER
# ---------------------------------------------------------------------------
#
# `validate_security_config` (crates/ah-rest-server/src/server.rs:3765) demands
# four pieces of 32-byte key material and a JWT secret. Committing any of them
# would publish a key that then has to be assumed compromised for every
# deployment that ever copied this file, and the repository's own policy is that
# the dev/test KEK must never be able to serve production
# (crates/ah-rest-server/src/config.rs:188-194).
#
# `.env` is gitignored, so it would satisfy the letter of that. It is still the
# wrong home: `.envrc` loads `.env` with `dotenv_if_exists` into EVERY shell in
# this worktree, so an SSO KEK placed there is in the environment of every
# process a developer starts, including ones that have no business holding it.
#
# So the keys live in a per-worktree file under the same development state
# directory `scripts/dev-postgres-setup.sh` already uses for the PostgreSQL data
# directory -- outside the repository, so it cannot be committed by accident,
# and isolated per worktree, so two workspaces do not share one key. The file is
# created on first use with mode 0600 and never printed.
#
# Generate it by hand instead, if you prefer. `openssl rand -hex 32` is 32
# BYTES rendered as 64 hex characters, which is what the shared decoder
# (`ah_platform_api::hosted_boot::decode_kek`) wants; a 32-CHARACTER value is 16
# bytes, is rejected, and leaves the key UNSET rather than failing loudly here:
#
#   umask 077 && { for k in AH_ORG_CONTEXT_HMAC_KEY AH_SDK_TOKEN_HMAC_KEY \
#                           AH_EXECUTOR_CREDENTIAL_KEY SSO_SECRETS_KEK \
#                           AH_JWT_SECRET; do
#                    echo "$k=$(openssl rand -hex 32)"; done
#                  echo "SSO_SECRETS_KEK_ID=hosted-local-v1"; } > "$file"
#
# ---------------------------------------------------------------------------
# WHY THIS SCRIPT UNSETS VARIABLES AS WELL AS SETTING THEM
# ---------------------------------------------------------------------------
#
# A real-hosted serving process refuses to start if ANY environment variable
# that could carry a migration/owner database identity is visible to it
# (`is_forbidden_hosted_serving_database_environment_name`, config.rs:337-348).
# The rule is a prefix/suffix rule, not an allowlist of known names: every
# `PG*` and every `*DATABASE_URL` is forbidden except the three serving DSNs.
#
# That makes `AH_DEV_DATABASE_URL` -- which `scripts/dev-postgres-setup.sh`
# exports, and which `just dev-postgres-url` prints -- a forbidden name. It is a
# password-less local URL that grants nothing the serving process is not already
# given, so the refusal is about shape rather than danger; the check cannot tell
# the difference and must not try. Sourcing the Postgres setup script and then
# launching the server therefore fails with
#
#   AH_DEV_DATABASE_URL must not be present in a real-hosted serving process;
#   use the separate one-shot ah-migrate unit
#
# which is correct and has nothing to do with the hosted cell. We scrub it here
# so that failure cannot be mistaken for one.
#
# The migration DSN is exported as AH_HOSTED_LOCAL_MIGRATION_DSN -- a name that
# ends in neither `DATABASE_URL` nor starts with `PG` -- precisely so that it
# can survive in the shell. `scripts/hosted-local-bootstrap.sh` renames it to
# `AH_MIGRATION_DATABASE_URL` in the one-shot migrator's own environment only.

# Not `set -euo pipefail`: this file is sourced, and those options would be
# inherited by the caller's shell. Each step checks its own failure instead.

_ahl_fail() {
  echo "hosted-local-env: $*" >&2
  return 1
}

# The worktree-isolated PostgreSQL host/port, and the base directory they live
# under. `dev-postgres-setup.sh` is the authority on both; re-deriving the port
# here would be a second source of truth that drifts.
# shellcheck source=scripts/dev-postgres-setup.sh
if ! source "$(git rev-parse --show-toplevel)/scripts/dev-postgres-setup.sh" >/dev/null; then
  _ahl_fail "scripts/dev-postgres-setup.sh failed; cannot locate the dev PostgreSQL"
  return 1
fi

# `dev-postgres-setup.sh` exports the data directory rather than its own base
# directory, so strip the suffix it appends. Coupled to that script on purpose:
# the two files must agree on where a worktree's development state lives, and a
# second independent computation of the path is how they would stop agreeing.
AH_HOSTED_LOCAL_STATE_DIR="${AH_DEV_PGDATA%/postgres/data}"
if [ "$AH_HOSTED_LOCAL_STATE_DIR" = "$AH_DEV_PGDATA" ]; then
  _ahl_fail "AH_DEV_PGDATA ($AH_DEV_PGDATA) no longer ends in /postgres/data;
  scripts/dev-postgres-setup.sh changed its layout and this script must follow"
  return 1
fi
export AH_HOSTED_LOCAL_STATE_DIR

export AH_HOSTED_LOCAL_SECRETS_FILE="${AH_HOSTED_LOCAL_SECRETS_FILE:-$AH_HOSTED_LOCAL_STATE_DIR/hosted-local.env}"

# Create the secrets on first use. `openssl rand -hex 32` is 32 BYTES as 64 hex
# characters, which is what the shared decoder
# (`ah_platform_api::hosted_boot::decode_kek`) expects; a 32-CHARACTER value is
# 16 bytes and is rejected, leaving the key unset and the boot refusing with
# "require a 32-byte enterprise-SSO KEK".
if [ ! -f "$AH_HOSTED_LOCAL_SECRETS_FILE" ]; then
  if ! command -v openssl >/dev/null 2>&1; then
    _ahl_fail "openssl is not on PATH; cannot generate $AH_HOSTED_LOCAL_SECRETS_FILE
  (enter the dev shell, or write the file by hand -- see this script's header)"
    return 1
  fi
  mkdir -p "$AH_HOSTED_LOCAL_STATE_DIR" || return 1
  # The subshell keeps the restrictive umask from leaking into the caller's
  # shell, where it would silently tighten the mode of every file they create.
  (
    umask 077
    {
      echo "# Local real-hosted bring-up secrets for $(git rev-parse --show-toplevel)."
      echo "# Generated $(date -u +%Y-%m-%dT%H:%M:%SZ) by scripts/hosted-local-env.sh."
      echo "# Local development only. Never copy these into a deployment."
      echo "AH_ORG_CONTEXT_HMAC_KEY=$(openssl rand -hex 32)"
      echo "AH_SDK_TOKEN_HMAC_KEY=$(openssl rand -hex 32)"
      echo "AH_EXECUTOR_CREDENTIAL_KEY=$(openssl rand -hex 32)"
      echo "SSO_SECRETS_KEK=$(openssl rand -hex 32)"
      echo "SSO_SECRETS_KEK_ID=hosted-local-v1"
      echo "AH_JWT_SECRET=$(openssl rand -hex 32)"
    } >"$AH_HOSTED_LOCAL_SECRETS_FILE"
  ) || {
    _ahl_fail "could not write $AH_HOSTED_LOCAL_SECRETS_FILE"
    return 1
  }
  echo "hosted-local-env: generated $AH_HOSTED_LOCAL_SECRETS_FILE (mode 0600)" >&2
fi

# `set -a` exports every assignment the file makes without this script having to
# name them, so adding a key to the file is enough. The file is machine-written
# and 0600; it is not a general-purpose dotenv hook.
set -a
# shellcheck source=/dev/null
if ! source "$AH_HOSTED_LOCAL_SECRETS_FILE"; then
  set +a
  _ahl_fail "could not read $AH_HOSTED_LOCAL_SECRETS_FILE"
  return 1
fi
set +a

for _ahl_required in AH_ORG_CONTEXT_HMAC_KEY AH_SDK_TOKEN_HMAC_KEY \
  AH_EXECUTOR_CREDENTIAL_KEY SSO_SECRETS_KEK SSO_SECRETS_KEK_ID AH_JWT_SECRET; do
  if [ -z "${!_ahl_required:-}" ]; then
    unset _ahl_required
    _ahl_fail "$AH_HOSTED_LOCAL_SECRETS_FILE does not set every required key;
  delete it and re-source this script to regenerate"
    return 1
  fi
done
unset _ahl_required

# ---------------------------------------------------------------------------
# The three serving DSNs, and why they are three
# ---------------------------------------------------------------------------
#
# `boot_prepared_hosted_serving_cell` opens three pools and refuses the boot if
# any two of them authenticated as the SAME login
# (platform/crates/ah-platform-api/src/hosted_boot.rs:472-520). The split is the
# trust boundary, not bookkeeping: the request pool must be forced-RLS-bound,
# the maintenance pool is audited cross-tenant, and the worker pool carries the
# cross-organization read the request role must never have.
#
#   ah_request                  created LOGIN by the hosted RLS migration
#                               (platform/.../schema/rls.sql:72, :90)
#   ah_session_delivery_worker  created LOGIN by the product migration's
#                               `product_login_role_sql` (crates/ah-migrate/src/lib.rs:968),
#                               a member of ah_worker WITH SET so the pool's
#                               per-connection `SET ROLE ah_worker` succeeds
#   ah_maintenance_login        NOT created by any migration: `ah_maintenance`
#                               is NOLOGIN by design, so a separate login that
#                               may only `SET ROLE` to it has to be provisioned
#                               out of band. `scripts/hosted-local-bootstrap.sh`
#                               creates it, mirroring the NixOS VM test
#                               (nix/nixos-modules/tests/ah-access-point-test.nix:84-110).
#
# No passwords: the worktree PostgreSQL is initdb'd with `--auth=trust`
# (process-compose.dev.yaml), so a local TCP connection authenticates on the
# role name alone. `sslmode=disable` because the cluster has no TLS configured
# and the default `prefer` costs a failed negotiation round-trip per connection.
_ahl_dsn() {
  printf 'postgres://%s@%s:%s/agent_harbor?sslmode=disable' \
    "$1" "$AH_DEV_PGHOST" "$AH_DEV_PGPORT"
}

export AH_SERVING_DATABASE_URL="$(_ahl_dsn ah_request)"
export AH_WORKER_DATABASE_URL="$(_ahl_dsn ah_session_delivery_worker)"
export AH_MAINTENANCE_DATABASE_URL="$(_ahl_dsn ah_maintenance_login)"

# The one-shot migrator's privileged identity. On a `--auth=trust` worktree
# cluster that is the bootstrap superuser, which `initdb` names after the
# invoking OS user. Deliberately NOT spelled `AH_MIGRATION_DATABASE_URL` here:
# that name is forbidden in the serving process (see the header), and a shell
# that has it set cannot start the server at all.
export AH_HOSTED_LOCAL_SUPERUSER="${AH_HOSTED_LOCAL_SUPERUSER:-$(id -un)}"
export AH_HOSTED_LOCAL_MIGRATION_DSN="$(_ahl_dsn "$AH_HOSTED_LOCAL_SUPERUSER")"
unset -f _ahl_dsn

# Where the server binds. Kept in step with `configs/rest-server-hosted-local.toml`
# by assertion rather than by comment: the smoke check reads the config and
# refuses a mismatch, because a probe aimed at a port nothing is listening on is
# indistinguishable from a server that failed to boot.
export AH_HOSTED_LOCAL_CONFIG="${AH_HOSTED_LOCAL_CONFIG:-configs/rest-server-hosted-local.toml}"
export AH_HOSTED_LOCAL_BIND="${AH_HOSTED_LOCAL_BIND:-127.0.0.1:8090}"

# ---------------------------------------------------------------------------
# The scrub. See the header: this is a precondition of the serving boot, not
# hygiene.
# ---------------------------------------------------------------------------
# Mirrors `is_forbidden_hosted_serving_database_environment_name`
# (crates/ah-rest-server/src/config.rs:337-348) exactly: every `PG*` name, and
# every `*DATABASE_URL` except the three serving DSNs. Derived from the live
# environment rather than from a hardcoded list, so a variable some other tool
# exports is scrubbed too -- a hardcoded list would silently miss it and the
# refusal would name a variable this script claims to have handled.
while IFS='=' read -r _ahl_name _; do
  # `env` prints an exported value's embedded newlines as further lines, which
  # carry no `=` and are not variable names. Skipping anything that is not a
  # shell identifier keeps `unset` from being handed one of those -- it would
  # fail, and under the `-e` every `just` recipe runs with that aborts the
  # recipe with an error about a variable name nobody set.
  case "$_ahl_name" in
  '' | [^A-Za-z_]* | *[^A-Za-z0-9_]*) continue ;;
  AH_SERVING_DATABASE_URL | AH_WORKER_DATABASE_URL | AH_MAINTENANCE_DATABASE_URL) continue ;;
  PG* | *DATABASE_URL) unset "$_ahl_name" ;;
  esac
done < <(env)
unset _ahl_name
unset -f _ahl_fail
