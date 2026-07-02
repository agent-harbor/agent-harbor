#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Register the currently-active Telegram dev-bot with the local daemon's
# REST API.  Reads AH_TELEGRAM_BOT_TOKEN / AH_TELEGRAM_BOT_CHAT_ID / AH_TELEGRAM_BOT_AGENT /
# AH_TELEGRAM_BOT_WORKSPACE / AH_TELEGRAM_BOT_MODEL from the environment (populated by
# .envrc when AH_TELEGRAM_BOT_NICKNAME selects a profile) and shells out to
# `ah manager join telegram` with the right flags.
#
# The daemon's REST handler stores the token encrypted at rest using the
# master key from bot-key-init.

set -euo pipefail

if [ -z "${AH_TELEGRAM_BOT_NICKNAME:-}" ]; then
  echo "No active bot profile.  Run 'just telegram-bot-use <nickname>' first." >&2
  exit 1
fi
if [ -z "${AH_TELEGRAM_BOT_TOKEN:-}" ]; then
  echo "AH_TELEGRAM_BOT_TOKEN is not set.  Did you 'direnv reload' after bot-use?" >&2
  exit 1
fi

# Find the `ah` binary.  Prefer the workspace's debug build if it's around
# (matches the contributors' usual loop); fall back to the system PATH.
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"
AH_BIN=""
if [ -x "${TARGET_ROOT}/debug/ah" ]; then
  AH_BIN="${TARGET_ROOT}/debug/ah"
elif command -v ah >/dev/null 2>&1; then
  AH_BIN="$(command -v ah)"
else
  echo "Couldn't find the 'ah' binary on PATH and no debug build at"
  echo "  ${TARGET_ROOT}/debug/ah"
  echo "Build one with:  cargo build --bin ah -p ah-cli"
  exit 1
fi

ARGS=(manager join telegram --bot-token "$AH_TELEGRAM_BOT_TOKEN")
if [ -n "${AH_TELEGRAM_BOT_CHAT_ID:-}" ]; then
  ARGS+=(--chat-id "$AH_TELEGRAM_BOT_CHAT_ID")
fi
if [ -n "${AH_TELEGRAM_BOT_AGENT:-}" ]; then
  ARGS+=(--agent "$AH_TELEGRAM_BOT_AGENT")
fi
if [ -n "${AH_TELEGRAM_BOT_WORKSPACE:-}" ]; then
  ARGS+=(--workspace "$AH_TELEGRAM_BOT_WORKSPACE")
fi
if [ -n "${AH_TELEGRAM_BOT_MODEL:-}" ]; then
  ARGS+=(--model "$AH_TELEGRAM_BOT_MODEL")
fi

echo "Registering bot '${AH_TELEGRAM_BOT_NICKNAME}' with the local daemon..."
echo "  agent:     ${AH_TELEGRAM_BOT_AGENT:-(none)}"
echo "  chat_id:   ${AH_TELEGRAM_BOT_CHAT_ID:-(deep-link mode)}"
echo "  workspace: ${AH_TELEGRAM_BOT_WORKSPACE:-(none)}"

"$AH_BIN" "${ARGS[@]}"

echo
echo "Registered.  The daemon's multi-bot supervisor will spawn a worker"
echo "for this row within one notifier tick.  Verify with:"
echo "  just telegram-bot-stats"
