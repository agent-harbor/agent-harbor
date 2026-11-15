#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The Home Manager module's declared enrollment (Self-Hosted-Fleet.md §3.2.1):
# evaluates managed-config.nix, which evaluates the module through eval.nix for
# several declarations and checks the managed file it generates, the
# AH_MANAGED_CONFIG and AH_VAULT_PASSPHRASE_FILE it sets, and the assertions it
# raises. No VM, no Docker, no Home Manager; runs on any host with nix.

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
WORK=$(mktemp -d)
LOG="$WORK/test.log"
trap 'rm -rf "$WORK"' EXIT

fail() {
  echo "FAIL: $*" >&2
  echo "log: $LOG ($(wc -c <"$LOG" 2>/dev/null || echo 0) bytes)" >&2
  trap - EXIT
  exit 1
}

# The stub package and nix-store are never run: only the generated
# configuration is under test.
mkdir -p "$WORK/pkg/bin" "$WORK/nix/bin"
export HM_EVAL_REPO="$REPO_ROOT" HM_EVAL_PKG="$WORK/pkg" HM_EVAL_NIX_STORE="$WORK/nix/bin/nix-store" HM_EVAL_HOME="$WORK/home"
if ! result=$(nix eval --impure --raw --expr "
  let nixpkgs = builtins.getFlake \"nixpkgs\"; in
  import (builtins.getEnv \"HM_EVAL_REPO\" + \"/tests/nix-home-manager-module/managed-config.nix\") {
    lib = nixpkgs.lib;
    formats = nixpkgs.legacyPackages.\${builtins.currentSystem}.formats;
    package = builtins.getEnv \"HM_EVAL_PKG\";
    nixStoreBin = builtins.getEnv \"HM_EVAL_NIX_STORE\";
    home = builtins.getEnv \"HM_EVAL_HOME\";
  }" 2>>"$LOG"); then
  fail "the managed-config checks did not pass: $(grep -o 'assertion failed: [^;]*' "$LOG" | head -1)"
fi
[ "$result" = ok ] || fail "unexpected result: $result"

echo "ok: the module declares the enrollment in the managed file and names it to the daemon and the session"
