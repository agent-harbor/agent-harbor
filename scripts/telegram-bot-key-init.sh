#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Generate the master encryption key used by ah-bot-manager to wrap per-tenant
# DEKs in the channel_secrets table (M1 of the Telegram-Chat initiative).
#
# The key is 32 random bytes written to ~/.config/agent-harbor/token-key.bin
# with mode 0600.  Idempotent: refuses to overwrite an existing key unless
# --force is passed.  The server reads this path via
# ServerConfig::token_encryption_key_path (env: AH_TOKEN_ENCRYPTION_KEY_PATH).

set -euo pipefail

KEY_DIR="${HOME}/.config/agent-harbor"
KEY_PATH="${KEY_DIR}/token-key.bin"

FORCE=0
for arg in "$@"; do
  case "$arg" in
  --force | -f) FORCE=1 ;;
  --help | -h)
    cat <<EOF
Usage: just telegram-bot-key-init [--force]

Generates a 32-byte master encryption key at:
  ${KEY_PATH}

This key is consumed by ah-rest-server's ServerConfig::token_encryption_key_path
to wrap per-tenant DEKs that encrypt bot tokens stored in the channels DB.

Re-running the command is a no-op unless --force is passed.  Forcing
overwrites the key — every encrypted token in your local channels DB becomes
unrecoverable.  Only do this on a fresh dev workstation or when you're OK
re-registering every dev bot.

After running this, set the env var (see ~/.config/agent-harbor-dev/env):
  AH_TOKEN_ENCRYPTION_KEY_PATH=${KEY_PATH}
EOF
    exit 0
    ;;
  *)
    echo "Unknown argument: $arg" >&2
    echo "Run with --help for usage." >&2
    exit 2
    ;;
  esac
done

mkdir -p "$KEY_DIR"
chmod 0700 "$KEY_DIR"

if [ -f "$KEY_PATH" ] && [ "$FORCE" -ne 1 ]; then
  echo "Master key already exists at ${KEY_PATH}"
  echo "Re-run with --force to overwrite (destroys all encrypted tokens in your channels DB)."
  exit 0
fi

# 32 random bytes.  AES-256-GCM uses a 256-bit key.
head -c 32 /dev/urandom >"$KEY_PATH"
chmod 0600 "$KEY_PATH"

echo "✅ Master encryption key written to ${KEY_PATH}"
echo "   mode: $(stat -c '%a' "$KEY_PATH" 2>/dev/null || stat -f '%Op' "$KEY_PATH")"
echo "   size: $(stat -c '%s' "$KEY_PATH" 2>/dev/null || stat -f '%z' "$KEY_PATH") bytes"
echo ""
echo "Make sure this is set in ~/.config/agent-harbor-dev/env:"
echo "  AH_TOKEN_ENCRYPTION_KEY_PATH=${KEY_PATH}"
echo ""
echo "After updating that file, run 'direnv reload' in the worktree."
