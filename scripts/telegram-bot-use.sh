#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Switch the active Telegram dev-bot for this worktree by writing
# AH_TELEGRAM_BOT_NICKNAME=<nickname> into the worktree's .env file.  The .envrc
# loads ~/.config/agent-harbor-dev/telegram-bot-profiles/<nickname>.env when this
# variable is set, so all bot-* targets and `ah daemon` pick up the right
# token after a `direnv reload`.

set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "Usage: just telegram-bot-use <nickname>" >&2
  echo "Run 'just telegram-bot-list' to see available profiles." >&2
  exit 2
fi
NICKNAME="$1"

PROFILE_PATH="${HOME}/.config/agent-harbor-dev/telegram-bot-profiles/${NICKNAME}.env"
if [ ! -f "$PROFILE_PATH" ]; then
  echo "No profile at ${PROFILE_PATH}" >&2
  echo "Available profiles:" >&2
  ls "${HOME}/.config/agent-harbor-dev/telegram-bot-profiles" 2>/dev/null | sed 's/\.env$//' || true
  echo >&2
  echo "Create one with: just telegram-bot-add ${NICKNAME}" >&2
  exit 1
fi

ENV_PATH="${JUST_INVOCATION_DIR:-${PWD}}/.env"

# Strip any previous AH_TELEGRAM_BOT_NICKNAME line and any auto-managed marker block.
if [ -f "$ENV_PATH" ]; then
  TMP=$(mktemp "${ENV_PATH}.XXXXXX")
  grep -v '^AH_TELEGRAM_BOT_NICKNAME=' "$ENV_PATH" | grep -v '^# Managed by just telegram-bot-use' >"$TMP" || true
  mv "$TMP" "$ENV_PATH"
fi

# Append the new selection.
{
  if [ ! -s "${ENV_PATH:-/dev/null}" ] && [ ! -f "$ENV_PATH" ]; then
    : >"$ENV_PATH"
  fi
  echo "# Managed by just telegram-bot-use — $(date -Iseconds)"
  echo "AH_TELEGRAM_BOT_NICKNAME=${NICKNAME}"
} >>"$ENV_PATH"

echo "✅ Active bot for this worktree: ${NICKNAME}"
echo "   ${ENV_PATH} updated."
echo
echo "Run 'direnv reload' (or re-cd into this directory) to pick up"
echo "AH_TELEGRAM_BOT_TOKEN / AH_TELEGRAM_BOT_CHAT_ID / AH_TELEGRAM_BOT_AGENT from the profile."
