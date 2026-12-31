#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Launches the Playwright MCP server with the correct Chrome executable
# for the current platform. Used by .mcp.json to provide browser automation
# to AI coding agents (Claude, Codex, etc.).
#
# On macOS: prefers system Chrome, falls back to Nix-provided Chromium.
# On Linux: uses Nix-provided chromium or system chromium-browser.

set -euo pipefail

# --- Detect Chrome executable ---

find_chrome() {
  case "$(uname -s)" in
  Darwin)
    # Prefer system Chrome (the Nix playwright-driver.browsers Chromium
    # often crashes with SIGBUS on macOS due to code signing issues)
    local system_chrome="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    if [[ -x "$system_chrome" ]]; then
      echo "$system_chrome"
      return
    fi

    # Fall back to Nix-provided Chromium from playwright-driver.browsers
    if [[ -n "${PLAYWRIGHT_BROWSERS_PATH:-}" ]]; then
      local chrome_dir
      chrome_dir=$(ls -d "${PLAYWRIGHT_BROWSERS_PATH}"/chromium-*/chrome-mac* 2>/dev/null | head -1)
      if [[ -n "$chrome_dir" ]]; then
        if [[ -d "$chrome_dir/Google Chrome for Testing.app" ]]; then
          echo "$chrome_dir/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
          return
        elif [[ -d "$chrome_dir/Chromium.app" ]]; then
          echo "$chrome_dir/Chromium.app/Contents/MacOS/Chromium"
          return
        fi
      fi
    fi
    ;;
  Linux)
    # Nix-provided chromium (available in devshell)
    if command -v chromium &>/dev/null; then
      command -v chromium
      return
    fi
    # System chromium
    if command -v chromium-browser &>/dev/null; then
      command -v chromium-browser
      return
    fi
    # Google Chrome
    if command -v google-chrome-stable &>/dev/null; then
      command -v google-chrome-stable
      return
    fi
    ;;
  esac

  echo "ERROR: No usable Chrome/Chromium found." >&2
  echo "  macOS: Install Google Chrome to /Applications/" >&2
  echo "  Linux: Install chromium or google-chrome-stable" >&2
  exit 1
}

CHROME_EXECUTABLE=$(find_chrome)

# --- Detect user data directory ---

PROFILE_NAME="${AGENT_BROWSER_PROFILE:-default}"

if [[ -n "${PLAYWRIGHT_USER_DATA_DIR:-}" ]]; then
  USER_DATA_DIR="$PLAYWRIGHT_USER_DATA_DIR"
elif [[ "${AH_AGENT_SANDBOX:-}" == "1" ]]; then
  # A session does not open the agents' browser profiles itself: it drives a
  # signed-in profile through `ah browser`, which the daemon serves.
  USER_DATA_DIR="$(mktemp -d "${TMPDIR:-/tmp}/playwright-mcp-profile.XXXXXX")"
  # One line on stderr; the folder is left in TMPDIR (the server is exec'd).
  echo "playwright-mcp-server: in an agent sandbox, using a throw-away" \
    "browser profile, left in $USER_DATA_DIR; signed-in profiles are" \
    "reached through 'ah browser'" >&2
elif [[ "$(uname -s)" == "Darwin" ]]; then
  USER_DATA_DIR="$HOME/Library/Application Support/agent-browser-profiles/$PROFILE_NAME/browsers/chromium"
else
  USER_DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/agent-browser-profiles/$PROFILE_NAME/browsers/chromium"
fi

mkdir -p "$USER_DATA_DIR"

# --- Sanitize environment for Chrome on macOS ---
# The Nix devshell sets DYLD_LIBRARY_PATH which causes Chrome to crash
# with SIGBUS ("Mach rendezvous failed") on macOS. Chrome's multi-process
# architecture uses Mach IPC for shared memory, and DYLD_LIBRARY_PATH
# interferes with the child process bootstrapping.
if [[ "$(uname -s)" == "Darwin" ]]; then
  unset DYLD_LIBRARY_PATH
  unset DYLD_FALLBACK_LIBRARY_PATH
fi

# --- Launch Playwright MCP server ---

exec npx @playwright/mcp@latest \
  --browser chromium \
  --executable-path "$CHROME_EXECUTABLE" \
  --user-data-dir "$USER_DATA_DIR"
