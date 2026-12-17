#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# with-python3.sh COMMAND [ARG...]
#
# Runs COMMAND with a python3 on PATH, on any Linux CI runner its job's labels
# can reach. `[self-hosted, linux, x64]` matches both the NixOS bare-metal
# runners, which have nix but no python3, and the generic ephemeral pool, which
# has no nix (metacraft-labs/infra docs/runbooks/Ephemeral-Runner-Fleet.runbook.md,
# "Consequence for `runs-on`"). So:
#
#   1. where a nix program exists, python3 comes from the flake's own nixpkgs
#      (`nix shell --inputs-from .`), the pinned interpreter;
#   2. otherwise the runner's python3 on PATH is used;
#   3. otherwise it stops with a GitHub `::error::` naming both missing tools.
#
# Run it from the repository root (`--inputs-from .`). Checked by
# tests/runner_tool_fallbacks_contract.py.
set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "usage: with-python3.sh COMMAND [ARG...]" >&2
  exit 2
fi

# `type -P` finds programs only. The dev shell's BASH_ENV
# (scripts/nix-override-shim.sh) defines a `nix` shell function, so
# `command -v nix` is true even with no nix program on PATH, and `exec`
# cannot run a function.
if nix_bin=$(type -P nix); then
  exec "$nix_bin" shell --inputs-from . nixpkgs#python3 -c "$@"
fi

if type -P python3 >/dev/null; then
  exec "$@"
fi

echo "::error::with-python3.sh: this runner has neither nix nor python3 on PATH; ${1} needs python3" >&2
exit 1
