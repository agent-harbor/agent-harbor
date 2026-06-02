#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Print the currently-active Telegram dev-bot profile, including a quick
# summary of the loaded values.  Reads from the env (so it reflects what
# `ah daemon` and the bot-* targets will actually see in this shell).

set -euo pipefail

NICKNAME="${AH_TELEGRAM_BOT_NICKNAME:-}"
if [ -z "$NICKNAME" ]; then
  echo "No active bot profile."
  echo
  echo "Set one with:   just telegram-bot-use <nickname>"
  echo "Then run:       direnv reload"
  exit 0
fi

PROFILE_PATH="${HOME}/.config/agent-harbor-dev/telegram-bot-profiles/${NICKNAME}.env"
echo "Active bot:  ${NICKNAME}"
echo "Profile:     ${PROFILE_PATH}"
echo

if [ -n "${AH_TELEGRAM_BOT_TOKEN:-}" ]; then
  masked="$(printf '%s' "$AH_TELEGRAM_BOT_TOKEN" | head -c 6)...$(printf '%s' "$AH_TELEGRAM_BOT_TOKEN" | tail -c 4)"
  echo "  AH_TELEGRAM_BOT_TOKEN     = ${masked}"
else
  echo "  AH_TELEGRAM_BOT_TOKEN     = (unset)"
fi
echo "  AH_TELEGRAM_BOT_CHAT_ID   = ${AH_TELEGRAM_BOT_CHAT_ID:-(unset — deep-link mode)}"
echo "  AH_TELEGRAM_BOT_AGENT     = ${AH_TELEGRAM_BOT_AGENT:-(unset)}"
echo "  AH_TELEGRAM_BOT_WORKSPACE = ${AH_TELEGRAM_BOT_WORKSPACE:-(unset)}"
if [ -n "${AH_TELEGRAM_BOT_MODEL:-}" ]; then
  echo "  AH_TELEGRAM_BOT_MODEL     = ${AH_TELEGRAM_BOT_MODEL}"
fi

if [ -n "${AH_TELEGRAM_BOT_TOKEN:-}" ] && [ ! -f "$PROFILE_PATH" ]; then
  echo
  echo "⚠️  Env says nickname='${NICKNAME}' but ${PROFILE_PATH} is missing."
  echo "   The values above came from somewhere else (probably the worktree .env)."
fi
