#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Delete a Telegram dev-bot profile from
# ~/.config/agent-harbor-dev/telegram-bot-profiles/.  Does NOT unregister the bot
# from the running daemon — use `ah manager leave telegram` (or
# DELETE /api/v1/manager/channels/<id>) for that.

set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "Usage: just telegram-bot-remove <nickname>" >&2
  exit 2
fi
NICKNAME="$1"

PROFILE_DIR="${HOME}/.config/agent-harbor-dev/telegram-bot-profiles"
PROFILE_PATH="${PROFILE_DIR}/${NICKNAME}.env"

if [ ! -f "$PROFILE_PATH" ]; then
  echo "No profile at ${PROFILE_PATH}"
  exit 0
fi

rm -f "$PROFILE_PATH"
echo "Removed ${PROFILE_PATH}"

# If this was the active profile, warn that the worktree .env still
# points at it.  Don't auto-edit — the dev may want to pick a different
# nickname or just unset it.
if [ "${AH_TELEGRAM_BOT_NICKNAME:-}" = "$NICKNAME" ]; then
  echo
  echo "⚠️  This was the active profile for this shell."
  echo "   Pick another with: just telegram-bot-use <other-nickname>"
  echo "   Or clear it: sed -i '/^AH_TELEGRAM_BOT_NICKNAME=/d' .env && direnv reload"
fi

echo
echo "Note: the bot is still registered with the daemon (if you ran 'just telegram-bot-register')."
echo "Unregister it with:  ah manager leave telegram"
