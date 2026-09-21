#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke: every provisioned coding agent reports its PINNED version.
#
# This is the runnable form of the assertion the M6 verification names
# `e2e_agent_harbor_agent_clis_from_catalog` — "each provisioned agent CLI
# reports its pinned version and completes a credential-free local smoke
# command" — as a shell smoke that runs in the activated dev environment. The
# formal Rust e2e that realizes each agent from the catalog through the
# harness remains a separate follow-up; this catches the failure that matters
# most in practice (a pin silently drifting) with far less machinery, and it
# already earned its keep: it is what surfaced Copilot self-updating from its
# 1.0.83 pin to 1.0.85, which the launcher fixes (`fix(review)` / `fix(agents)`)
# now pin with `--no-auto-update`.
#
# Two provisioning channels, matching how the dev environment supplies the
# agents:
#
#   * STORE agents (`uses:` in repro.nim) run through `repro exec -- <name>`;
#   * npm agents (materialized by `repro run setup-agent-tools` into
#     `.repro/agent-tools`) run through their installed launchers.
#
# Copilot is invoked with `--no-auto-update`: off that flag it downloads a
# newer build into a user dir and runs THAT (it has no environment-variable
# disable), so the flag is what makes it report the version that was pinned.
#
# Exit non-zero if any agent's reported version does not contain its pin.

set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Pins mirror the catalog's inventory (reprobuild-llm-agent-packages
# inventory/upstream.toml) and this repo's scripts/agent-tools/package.json.
STORE_AGENTS=(
  "codex|codex|0.154.0"
  "claude|claude|2.1.272"
  "goose|goose|1.50.1"
  "opencode|opencode|1.18.31"
  "copilot|copilot --no-auto-update|1.0.83"
)
NODE_AGENTS=(
  "gemini|.repro/agent-tools/node_modules/@google/gemini-cli/bundle/gemini.js|0.59.0"
  "qwen|.repro/agent-tools/node_modules/@qwen-code/qwen-code/cli-entry.js|0.23.4"
)

fail=0

check() { # name reported pin
  local name="$1" reported="$2" pin="$3"
  if printf '%s' "$reported" | grep -qF "$pin"; then
    printf 'PASS  %-9s %s\n' "$name" "$pin"
  else
    printf 'FAIL  %-9s expected %s, got: %s\n' "$name" "$pin" "$reported"
    fail=1
  fi
}

for row in "${STORE_AGENTS[@]}"; do
  IFS='|' read -r name invocation pin <<<"$row"
  reported=$(repro exec -- $invocation --version 2>&1 | tr -d '\r' | grep -oiE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)
  check "$name" "$reported" "$pin"
done

NODE=$(command -v node || true)
for row in "${NODE_AGENTS[@]}"; do
  IFS='|' read -r name entry pin <<<"$row"
  if [[ -z "$NODE" || ! -f "$entry" ]]; then
    printf 'SKIP  %-9s (node or entry missing; run `repro run setup-agent-tools`)\n' "$name"
    continue
  fi
  reported=$("$NODE" "$entry" --version 2>&1 | tr -d '\r' | grep -oiE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)
  check "$name" "$reported" "$pin"
done

exit "$fail"
