#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# `just check-cargo-deny` (specs/Dependency-Advisories.md): the
# config check's tests, the config check with its dates and the advisory
# database's age, then cargo-deny over the workspace. Nothing touches the
# network: the advisory database is the pinned snapshot the dev shell names
# (AH_RUSTSEC_ADVISORY_DB, a store path), opened with --disable-fetch, and
# Cargo reads the graph offline from the lock file, unchanged (--locked). The
# `platform` submodule and the crates must be on this host already: `cargo
# fetch --locked` gets the crates.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"

: "${AH_RUSTSEC_ADVISORY_DB:?run in the dev shell: it names the pinned advisory database}"
python3 -m unittest -q scripts/test_check_cargo_deny_config.py scripts/test_bump_advisory_db.py
python3 scripts/check_cargo_deny_config.py --promotion

repos=("$AH_RUSTSEC_ADVISORY_DB"/advisory-db-*)
if [[ ${#repos[@]} -ne 1 || ! -d ${repos[0]} ]]; then
  echo "check-cargo-deny: no single advisory-db repository under $AH_RUSTSEC_ADVISORY_DB" >&2
  exit 1
fi
repo="${repos[0]}"

# cargo-deny takes a lock file in db-path, so db-path is a scratch directory
# holding a link to the read-only snapshot.
db="$(mktemp -d)"
trap 'rm -rf -- "${db:?}"' EXIT
ln -s "$repo" "$db/"

echo "check-cargo-deny: advisory database read offline from $repo"
# The snapshot belongs to the store's owner, so git (which cargo-deny runs to
# date the snapshot by its commit) needs it named in safe.directory.
GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0="$repo" \
  AH_CARGO_DENY_DB_PATH="$db" CARGO_NET_OFFLINE=true \
  cargo deny --all-features --locked check --disable-fetch advisories bans
