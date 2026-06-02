#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Set the developer's profile-wide default Telegram dev-bot by writing
# AH_TELEGRAM_BOT_NICKNAME=<nickname> into ~/.config/agent-harbor-dev/env (the
# same file `just user-setup` populates with code-signing identities).
#
# Worktrees pick this up via .envrc unless they've already chosen their
# own bot with `just telegram-bot-use <other>` — the worktree's gitignored .env
# is loaded AFTER the global file, so a worktree-local nickname wins.

set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "Usage: just profile-wide-telegram-bot-use <nickname>" >&2
  echo "Run 'just telegram-bot-list' to see available profiles." >&2
  exit 2
fi
NICKNAME="$1"

PROFILE_PATH="${HOME}/.config/agent-harbor-dev/telegram-bot-profiles/${NICKNAME}.env"
if [ ! -f "$PROFILE_PATH" ]; then
  echo "No bot profile at ${PROFILE_PATH}" >&2
  echo >&2
  echo "Available profiles:" >&2
  ls "${HOME}/.config/agent-harbor-dev/telegram-bot-profiles" 2>/dev/null | sed 's/\.env$//' || true
  echo >&2
  echo "Create one with: just telegram-bot-add ${NICKNAME}" >&2
  exit 1
fi

GLOBAL_ENV_DIR="${HOME}/.config/agent-harbor-dev"
GLOBAL_ENV="${GLOBAL_ENV_DIR}/env"
mkdir -p "$GLOBAL_ENV_DIR"

# Strip any previous AH_TELEGRAM_BOT_NICKNAME selection and its management marker.
if [ -f "$GLOBAL_ENV" ]; then
  TMP=$(mktemp "${GLOBAL_ENV}.XXXXXX")
  grep -v '^AH_TELEGRAM_BOT_NICKNAME=' "$GLOBAL_ENV" |
    grep -v '^# Managed by just profile-wide-telegram-bot-use' >"$TMP" || true
  mv "$TMP" "$GLOBAL_ENV"
fi

# Ensure the file exists before appending, so the heredoc lands cleanly.
[ -f "$GLOBAL_ENV" ] || : >"$GLOBAL_ENV"

{
  echo "# Managed by just profile-wide-telegram-bot-use — $(date -Iseconds)"
  echo "AH_TELEGRAM_BOT_NICKNAME=${NICKNAME}"
} >>"$GLOBAL_ENV"

echo "✅ Profile-wide default bot: ${NICKNAME}"
echo "   ${GLOBAL_ENV} updated."
echo

# Detect any worktree-local override that would shadow this.
WORKTREE_ENV="${JUST_INVOCATION_DIR:-${PWD}}/.env"
if [ -f "$WORKTREE_ENV" ] && grep -q '^AH_TELEGRAM_BOT_NICKNAME=' "$WORKTREE_ENV"; then
  LOCAL_NICK=$(grep '^AH_TELEGRAM_BOT_NICKNAME=' "$WORKTREE_ENV" | head -n1 | cut -d= -f2-)
  if [ "$LOCAL_NICK" != "$NICKNAME" ]; then
    echo "⚠️  This worktree has its own selection (AH_TELEGRAM_BOT_NICKNAME=${LOCAL_NICK})"
    echo "   in ${WORKTREE_ENV} — it wins over the profile-wide default here."
    echo "   Clear it with:"
    echo "     sed -i '/^AH_TELEGRAM_BOT_NICKNAME=/d; /^# Managed by just telegram-bot-use/d' ${WORKTREE_ENV}"
    echo
  fi
fi

echo "Run 'direnv reload' in any worktree to pick up the new default."
