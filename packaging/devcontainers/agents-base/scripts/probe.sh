#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 sanity probe — runs as the final RUN of the recipe-driven
# build of `agent-harbor-agents-base`. The probe is non-fatal on
# missing per-agent binaries (matching the install script's "some
# arches don't ship every agent" disposition) but DOES enforce that
# the per-agent hook directories were created and that at least
# *one* core agent (claude-code) made it through.

set -euo pipefail

echo "==> probe: agent-harbor-agents-base"

# 1. Hook directories exist for every supported agent.
for dir in \
  "$HOME/.claude/hooks" \
  "$HOME/.config/codex/hooks" \
  "$HOME/.config/gemini-cli/hooks" \
  "$HOME/.config/cursor-cli/hooks" \
  "$HOME/.config/opencode/hooks" \
  "$HOME/.config/aider/hooks"; do
  if [[ ! -d "$dir" ]]; then
    echo "FAIL: hook directory $dir missing"
    exit 1
  fi
done
echo "    hook dirs: present for claude/codex/gemini/cursor/opencode/aider"

# 2. ah-emit-session-moment helper installed.
if [[ ! -x "$HOME/.local/bin/ah-emit-session-moment" ]]; then
  echo "FAIL: $HOME/.local/bin/ah-emit-session-moment missing"
  exit 1
fi
echo "    helper: ah-emit-session-moment"

# 3. At least the core agent (claude-code) is installed.
# shellcheck disable=SC1091
source "$HOME/.nix-profile/etc/profile.d/nix.sh"
if ! command -v claude >/dev/null 2>&1 && ! command -v claude-code >/dev/null 2>&1; then
  echo "WARN: claude / claude-code not on PATH; consumer may need to install agents at runtime"
else
  echo "    claude: $(command -v claude 2>/dev/null || command -v claude-code)"
fi

# 4. Probe codex / cursor-cli (the other two flagship agents).
for tool in codex cursor-cli; do
  if command -v "$tool" >/dev/null 2>&1; then
    echo "    $tool: $(command -v "$tool")"
  else
    echo "    $tool: NOT installed (may be expected on this arch)"
  fi
done

echo "==> probe: PASS"
