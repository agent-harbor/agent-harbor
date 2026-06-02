#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# List Telegram dev-bot profiles in ~/.config/agent-harbor-dev/telegram-bot-profiles/,
# marking the currently active profile (AH_TELEGRAM_BOT_NICKNAME).

set -euo pipefail

PROFILE_DIR="${HOME}/.config/agent-harbor-dev/telegram-bot-profiles"
ACTIVE="${AH_TELEGRAM_BOT_NICKNAME:-}"

if [ ! -d "$PROFILE_DIR" ]; then
  echo "No profiles yet.  Create one with: just telegram-bot-add <nickname>"
  exit 0
fi

shopt -s nullglob
PROFILES=("$PROFILE_DIR"/*.env)
if [ "${#PROFILES[@]}" -eq 0 ]; then
  echo "No profiles in ${PROFILE_DIR}"
  echo "Create one with: just telegram-bot-add <nickname>"
  exit 0
fi

# Column header
printf '%-2s %-20s %-12s %-9s %-20s\n' ' ' 'NICKNAME' 'CHAT_ID' 'AGENT' 'WORKSPACE'
printf '%-2s %-20s %-12s %-9s %-20s\n' '--' '--------' '-------' '-----' '---------'

for path in "${PROFILES[@]}"; do
  name=$(basename "$path" .env)
  # Read values without sourcing — never execute the file
  chat_id=$(grep -E '^AH_TELEGRAM_BOT_CHAT_ID=' "$path" | head -n1 | cut -d= -f2- || true)
  agent=$(grep -E '^AH_TELEGRAM_BOT_AGENT=' "$path" | head -n1 | cut -d= -f2- || true)
  workspace=$(grep -E '^AH_TELEGRAM_BOT_WORKSPACE=' "$path" | head -n1 | cut -d= -f2- || true)
  [ -n "$chat_id" ] || chat_id='(deep-link)'
  [ -n "$agent" ] || agent='(none)'
  [ -n "$workspace" ] || workspace='(none)'
  # Truncate workspace for the table
  if [ ${#workspace} -gt 20 ]; then
    workspace="…${workspace: -19}"
  fi
  marker=' '
  if [ "$name" = "$ACTIVE" ]; then
    marker='*'
  fi
  printf '%-2s %-20s %-12s %-9s %-20s\n' "$marker" "$name" "$chat_id" "$agent" "$workspace"
done

echo
if [ -n "$ACTIVE" ]; then
  echo "* = active (AH_TELEGRAM_BOT_NICKNAME=${ACTIVE})"
else
  echo "No active profile.  Switch with: just telegram-bot-use <nickname>"
fi
