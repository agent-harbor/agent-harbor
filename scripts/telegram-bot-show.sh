#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Print one Telegram dev-bot profile's contents with the token masked.
# Defaults to the active profile (AH_TELEGRAM_BOT_NICKNAME).

set -euo pipefail

NICKNAME="${1:-${AH_TELEGRAM_BOT_NICKNAME:-}}"
if [ -z "$NICKNAME" ]; then
  echo "Usage: just telegram-bot-show [<nickname>]" >&2
  echo "Or set AH_TELEGRAM_BOT_NICKNAME / use 'just telegram-bot-use <nickname>' first." >&2
  exit 2
fi

PROFILE_PATH="${HOME}/.config/agent-harbor-dev/telegram-bot-profiles/${NICKNAME}.env"
if [ ! -f "$PROFILE_PATH" ]; then
  echo "No profile at ${PROFILE_PATH}" >&2
  echo "Create one with: just telegram-bot-add ${NICKNAME}" >&2
  exit 1
fi

echo "${PROFILE_PATH}:"
echo
while IFS='' read -r line || [ -n "$line" ]; do
  case "$line" in
  AH_TELEGRAM_BOT_TOKEN=*)
    val="${line#AH_TELEGRAM_BOT_TOKEN=}"
    masked="$(printf '%s' "$val" | head -c 6)...$(printf '%s' "$val" | tail -c 4)"
    echo "AH_TELEGRAM_BOT_TOKEN=${masked}"
    ;;
  *) echo "$line" ;;
  esac
done <"$PROFILE_PATH"
