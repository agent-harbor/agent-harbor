# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Where the voice PoC keeps its Gemini API key, and how a process reads it
# back (VMP-M8; keys/README.md says why this store was chosen). Sourced by
# gemini-key-setup (which seals the key), with-gemini-key and
# conductor/run.sh (which read it). Bash 3.2 compatible: the operator may run
# it with macOS's /bin/bash.
#
# The store is the user's default macOS Keychain (the login keychain), one
# generic-password item. Every access goes through /usr/bin/security, which
# the item's access list trusts because it created the item, so reading it
# back raises no Keychain prompt. The key is handed over only through
# command substitution and the environment, never through argv: a process's
# argv is visible to every user in `ps`, and the key never touches a file.
# https://ss64.com/mac/security.html ("add-generic-password",
# "find-generic-password -w")

VOICE_GEMINI_KEY_SERVICE="agent-harbor.voice-poc.gemini-api-key"
VOICE_GEMINI_KEY_ACCOUNT="GEMINI_API_KEY"
VOICE_GEMINI_KEY_LABEL="Agent Harbor voice PoC: Gemini API key"

# Exit status 0 when this host has the store (macOS with `security`).
voice_gemini_key_store_available() {
  [[ "$(uname -s)" == Darwin ]] && command -v security >/dev/null 2>&1
}

# Print the sealed key on stdout (for command substitution only); exit status
# 1 with nothing printed when no key is sealed. security's own "could not be
# found" message is dropped: the caller says what to do instead.
voice_gemini_key_read() {
  security find-generic-password -s "$VOICE_GEMINI_KEY_SERVICE" \
    -a "$VOICE_GEMINI_KEY_ACCOUNT" -w 2>/dev/null
}

# Export GEMINI_API_KEY from the store unless GEMINI_API_KEY or
# GOOGLE_API_KEY is already set (an explicit key wins, as in talkers.py).
# Returns 1 with a message on stderr when the store is missing or empty.
voice_gemini_key_export() {
  if [[ -n "${GEMINI_API_KEY:-}" || -n "${GOOGLE_API_KEY:-}" ]]; then
    return 0
  fi
  if ! voice_gemini_key_store_available; then
    echo "error: the Gemini key store is the macOS Keychain; this host has none ($(uname -s))." >&2
    echo "Set GEMINI_API_KEY in the environment for one run instead." >&2
    return 1
  fi
  local key
  if ! key="$(voice_gemini_key_read)" || [[ -z "$key" ]]; then
    echo "error: no Gemini API key is sealed in the Keychain (item ${VOICE_GEMINI_KEY_SERVICE})." >&2
    echo "Run: just voice-gemini-key-setup" >&2
    return 1
  fi
  export GEMINI_API_KEY="$key"
}
