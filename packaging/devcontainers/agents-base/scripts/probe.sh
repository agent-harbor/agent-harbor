#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11/SC28 sanity probe — runs as the final RUN of the recipe-driven
# build of `agent-harbor-agents-base`. The probe enforces the hook
# bridge plus the core agent binaries required for review sessions so
# recipe builds fail before publishing an incomplete environment.
#
# Flavor-aware: the hybrid SC11 image runs as `vscode` (UID 1000),
# while the SC28 flavors run as `agent` (UID 605). HOME is taken
# from the environment so the probe works in both layouts.

set -euo pipefail

echo "==> probe: agent-harbor-agents-base"

USER_HOME="${HOME:-/home/agent}"
if [[ ! -d "${USER_HOME}" ]] && [[ -d /home/vscode ]]; then
  USER_HOME=/home/vscode
fi

# 1. Hook directories exist for every supported agent.
for dir in \
  "${USER_HOME}/.claude/hooks" \
  "${USER_HOME}/.config/codex/hooks" \
  "${USER_HOME}/.config/gemini-cli/hooks" \
  "${USER_HOME}/.config/cursor-cli/hooks" \
  "${USER_HOME}/.config/opencode/hooks" \
  "${USER_HOME}/.config/aider/hooks"; do
  if [[ ! -d "$dir" ]]; then
    echo "FAIL: hook directory $dir missing"
    exit 1
  fi
done
echo "    hook dirs: present for claude/codex/gemini/cursor/opencode/aider"

# 2. ah-emit-session-moment helper installed.
if [[ ! -x "${USER_HOME}/.local/bin/ah-emit-session-moment" ]]; then
  echo "FAIL: ${USER_HOME}/.local/bin/ah-emit-session-moment missing"
  exit 1
fi
echo "    helper: ah-emit-session-moment"

# 3. Core agents are installed.
# Nix profile (hybrid + nixos flavors) and npm-global (ubuntu flavor)
# both surface these tools on PATH.
if [[ -f "${USER_HOME}/.nix-profile/etc/profile.d/nix.sh" ]]; then
  # shellcheck disable=SC1091
  source "${USER_HOME}/.nix-profile/etc/profile.d/nix.sh"
fi

for tool in claude codex claude-code-acp codex-acp gemini opencode qwen goose; do
  if command -v "$tool" >/dev/null 2>&1; then
    echo "    $tool: $(command -v "$tool")"
  else
    echo "FAIL: $tool not on PATH"
    exit 1
  fi
done

echo "==> probe: PASS"
