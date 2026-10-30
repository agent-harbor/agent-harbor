#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Run `ah-rest-server` on the REAL-HOSTED surface against the worktree's
# development PostgreSQL.
#
#   just start-rest-server-hosted-local      # foreground, Ctrl-C to stop
#   scripts/hosted-local-serve.sh [extra ah-rest-server args...]
#
# This is the serving half of the local bring-up; `scripts/hosted-local-bootstrap.sh`
# is the preparation half and must have run against this database at least once.
# `scripts/hosted-local-smoke.sh` launches this same script rather than
# duplicating the launch, so there is one way to start the hosted server and the
# smoke check cannot pass against a differently-configured process.
#
# WHY THIS IS NOT `just start-rest-server-multi-tenant`
#
# That recipe's name promises this and does not deliver it. It loads
# `configs/rest-server-test.toml`, which sets neither `[platform] enabled` nor
# `[server] deployment_mode`, so `ServerConfig::is_real_hosted`
# (crates/ah-rest-server/src/config.rs:1021-1025) is false and the server takes
# the single-user/OSS branch at crates/ah-rest-server/src/server.rs:272. It also
# exports `DATABASE_URL`, which a real-hosted boot refuses outright. Both
# differences are invisible in its output: it starts, binds and answers.
# `configs/rest-server-hosted-local.toml` plus this script is the path that
# actually reaches `boot_real_hosted_cell`.

set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"

# shellcheck source=scripts/hosted-local-env.sh
source scripts/hosted-local-env.sh

# The config file and the bind address have to agree, and nothing structural
# makes them: the config carries `bind_addr`, while the smoke check and this
# script's `--bind` argument carry `AH_HOSTED_LOCAL_BIND`. A silent disagreement
# is the worst of the available failures -- the server binds one port while
# every probe is aimed at another, and "no answer" reads identically to "did not
# boot". So read the config's own value and refuse a mismatch.
config_bind="$(sed -n 's/^[[:space:]]*bind_addr[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
  "$AH_HOSTED_LOCAL_CONFIG" | head -n1)"
if [ -z "$config_bind" ]; then
  echo "hosted-local-serve: $AH_HOSTED_LOCAL_CONFIG declares no [server] bind_addr" >&2
  exit 1
fi
if [ "$config_bind" != "$AH_HOSTED_LOCAL_BIND" ]; then
  echo "hosted-local-serve: $AH_HOSTED_LOCAL_CONFIG binds $config_bind but" >&2
  echo "  AH_HOSTED_LOCAL_BIND says $AH_HOSTED_LOCAL_BIND; they must agree." >&2
  exit 1
fi

echo "hosted-local-serve: serving db role=ah_request, worker=ah_session_delivery_worker, maintenance=ah_maintenance_login"

# Build, then `exec` the BINARY -- deliberately not `cargo run`.
#
# `cargo run` leaves `cargo` as the parent of the server, and `cargo` is not a
# reliable signal relay: a `SIGTERM` delivered to it can leave the server still
# holding the bind address. That matters here because the smoke check starts
# this script in the background and stops it by signalling the pid it was given.
# An orphan surviving one run makes the NEXT run's "the server answers" check
# pass against the previous process -- a vacuous pass that would also survive
# the server failing to start at all. With `exec`, the pid the caller holds IS
# the server.
#
# The target directory is read from `cargo metadata` rather than assumed to be
# `./target`: `scripts/nix-env.sh` may hand the build a shared
# `CARGO_TARGET_DIR`, and a hardcoded path would silently exec a stale binary
# from a previous layout -- or none at all.
echo "hosted-local-serve: building ah-rest-server"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
cargo build -p ah-rest-server --bin ah-rest-server
target_dir="$(cargo metadata --no-deps --format-version 1 | jq -r '.target_directory')"
server_bin="$target_dir/debug/ah-rest-server"
if [ ! -x "$server_bin" ]; then
  echo "hosted-local-serve: $server_bin is missing after a successful build;" >&2
  echo "  cargo metadata reported target_directory=$target_dir" >&2
  exit 1
fi

echo "hosted-local-serve: config=$AH_HOSTED_LOCAL_CONFIG bind=$AH_HOSTED_LOCAL_BIND"
echo "hosted-local-serve: exec $server_bin"

# `--bind` is passed as well as configured so the process's own argv states the
# address a reader is about to probe.
exec "$server_bin" \
  --config "$AH_HOSTED_LOCAL_CONFIG" \
  --bind "$AH_HOSTED_LOCAL_BIND" \
  "$@"
