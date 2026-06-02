#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Add a Telegram dev-bot profile.  Profiles live at
# ~/.config/agent-harbor-dev/telegram-bot-profiles/<nickname>.env and are loaded by
# .envrc when AH_TELEGRAM_BOT_NICKNAME=<nickname> is set in the worktree .env.
#
# Usage:
#   just telegram-bot-add <nickname>                       # prompts for token + chat_id
#   AH_TELEGRAM_BOT_TOKEN=… just telegram-bot-add <nickname>        # token from env, prompts for chat_id
#   AH_TELEGRAM_BOT_TOKEN=… AH_TELEGRAM_BOT_CHAT_ID=… just telegram-bot-add <nickname>   # fully non-interactive
#
# The token is never echoed.  The profile file is mode 0600.

set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "Usage: just telegram-bot-add <nickname>" >&2
  exit 2
fi
NICKNAME="$1"

case "$NICKNAME" in
*/* | *..* | "" | --*)
  echo "Invalid nickname: $NICKNAME" >&2
  echo "Use a short kebab-case label like 'dev1', 'staging', 'tg-test'." >&2
  exit 2
  ;;
esac

PROFILE_DIR="${HOME}/.config/agent-harbor-dev/telegram-bot-profiles"
PROFILE_PATH="${PROFILE_DIR}/${NICKNAME}.env"

mkdir -p "$PROFILE_DIR"
chmod 0700 "$PROFILE_DIR"

if [ -f "$PROFILE_PATH" ]; then
  echo "Profile already exists at ${PROFILE_PATH}"
  echo "Edit it directly or remove it with: just telegram-bot-remove ${NICKNAME}"
  exit 1
fi

# ----- Token: env > prompt -----
TOKEN="${AH_TELEGRAM_BOT_TOKEN:-}"
if [ -z "$TOKEN" ]; then
  if [ ! -t 0 ]; then
    echo "AH_TELEGRAM_BOT_TOKEN is required when stdin is not a TTY." >&2
    exit 2
  fi
  echo "Get a fresh token by DMing @BotFather → /newbot."
  read -rsp "Paste the BotFather token for '${NICKNAME}': " TOKEN
  echo
fi
if [ -z "$TOKEN" ]; then
  echo "Empty token; aborting." >&2
  exit 2
fi

# Loose sanity: tokens look like <numeric>:<base64-ish>
if ! printf '%s' "$TOKEN" | grep -qE '^[0-9]+:[A-Za-z0-9_-]+$'; then
  echo "Warning: token doesn't match the typical <id>:<secret> shape." >&2
  echo "Continuing anyway — Telegram will reject it if it's wrong." >&2
fi

# ----- chat_id: env > prompt > auto-discover -----
CHAT_ID="${AH_TELEGRAM_BOT_CHAT_ID:-}"
if [ -z "$CHAT_ID" ]; then
  if [ -t 0 ]; then
    echo
    echo "Telegram chat_id pins this bot to one user (M0/M1 chat_id gate)."
    echo "Leave blank to use M5 deep-link mode (the bot accepts /start <token>"
    echo "links instead of a pinned chat_id)."
    read -rp "chat_id (or blank for deep-link mode): " CHAT_ID
  fi
fi

# Optional auto-discovery: when the user gave a token but no chat_id and
# asked for it, hit getUpdates once.  We don't do this automatically when
# they explicitly chose deep-link mode (left chat_id blank).
if [ -n "${AH_TELEGRAM_BOT_AUTODISCOVER_CHAT_ID:-}" ] && [ -z "$CHAT_ID" ]; then
  echo "Auto-discovering chat_id via getUpdates..."
  if command -v curl >/dev/null 2>&1 && command -v jq >/dev/null 2>&1; then
    DISCOVERED=$(curl -sS "https://api.telegram.org/bot${TOKEN}/getUpdates" |
      jq -r '.result[-1].message.chat.id // empty' || true)
    if [ -n "$DISCOVERED" ]; then
      echo "Discovered chat_id: ${DISCOVERED}"
      CHAT_ID="$DISCOVERED"
    else
      echo "No updates available — send the bot a message and retry, or leave blank for deep-link mode."
    fi
  fi
fi

# ----- Optional agent / workspace -----
AGENT="${AH_TELEGRAM_BOT_AGENT:-claude}"
WORKSPACE="${AH_TELEGRAM_BOT_WORKSPACE:-${PWD}}"
MODEL="${AH_TELEGRAM_BOT_MODEL:-}"

# ----- Write the profile file -----
{
  echo "# Telegram dev-bot profile: ${NICKNAME}"
  echo "# Created: $(date -Iseconds)"
  echo "# This file is loaded by .envrc when AH_TELEGRAM_BOT_NICKNAME=${NICKNAME}."
  echo "# Mode 0600 — keep the token here, never commit it."
  echo
  echo "AH_TELEGRAM_BOT_NICKNAME=${NICKNAME}"
  echo "AH_TELEGRAM_BOT_TOKEN=${TOKEN}"
  if [ -n "$CHAT_ID" ]; then
    echo "AH_TELEGRAM_BOT_CHAT_ID=${CHAT_ID}"
  fi
  echo "AH_TELEGRAM_BOT_AGENT=${AGENT}"
  echo "AH_TELEGRAM_BOT_WORKSPACE=${WORKSPACE}"
  if [ -n "$MODEL" ]; then
    echo "AH_TELEGRAM_BOT_MODEL=${MODEL}"
  fi
} >"$PROFILE_PATH"
chmod 0600 "$PROFILE_PATH"

echo
echo "✅ Profile saved: ${PROFILE_PATH}"
echo "   nickname:  ${NICKNAME}"
echo "   token:     $(printf '%s' "$TOKEN" | head -c 6)...$(printf '%s' "$TOKEN" | tail -c 4)"
if [ -n "$CHAT_ID" ]; then
  echo "   chat_id:   ${CHAT_ID}  (M0/M1 single-chat gate)"
else
  echo "   chat_id:   (none — M5 deep-link mode)"
fi
echo "   agent:     ${AGENT}"
echo "   workspace: ${WORKSPACE}"
echo
echo "Switch to this bot with:  just telegram-bot-use ${NICKNAME}"
echo "Then register it with:    just telegram-bot-register"
