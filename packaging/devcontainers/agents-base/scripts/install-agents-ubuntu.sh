#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC28 — install the agentic CLIs into the Layer-2.5 Ubuntu-flavor
# `agent-harbor-agents-base` image.
#
# Source of truth: `nix/package-sets/tools.nix`'s `aiCodingAgents`. We
# mirror the same agent list but install via npm / pip / direct
# download instead of `nix profile install` — matching the Family B
# charter (no Nix in the image).
#
# Per-package gating mirrors the SC11 Nix path's `lib.optional` blocks:
# each install is independent; failures are recorded but don't abort.

set -uo pipefail

OK_COUNT=0
FAIL_COUNT=0
FAILED=()

npm_install() {
  local pkg="$1"
  local display="${2:-$1}"
  echo "==> installing ${display} via npm" >&2
  if npm install -g "${pkg}" 2>&1 | tail -3; then
    OK_COUNT=$((OK_COUNT + 1))
    echo "    ok: ${display}" >&2
  else
    FAIL_COUNT=$((FAIL_COUNT + 1))
    FAILED+=("${display}")
    echo "    WARN: ${display} install failed (continuing)" >&2
  fi
}

# Node-shipped agents.
npm_install "@anthropic-ai/claude-code" "claude-code"
npm_install "@openai/codex" "codex"
npm_install "@anthropic-ai/claude-code-acp" "claude-code-acp"
npm_install "@google/gemini-cli" "gemini-cli"
npm_install "opencode-ai" "opencode"
npm_install "@cursor/cli" "cursor-cli"
npm_install "@githubnext/github-copilot-cli" "github-copilot-cli"
npm_install "@sourcegraph/amp" "amp"
npm_install "@qwen/qwen-code" "qwen-code"

# crush — Bubble Tea CLI; install via official curl script (POSIX
# `sh` only). Skipped on architectures that don't have an upstream
# release. The script writes to /usr/local/bin.
arch="$(uname -m)"
case "${arch}" in
x86_64 | amd64 | aarch64 | arm64)
  echo "==> installing crush via upstream installer" >&2
  if curl -fsSL https://raw.githubusercontent.com/charmbracelet/crush/main/install.sh |
    sh -s -- --to /usr/local/bin 2>&1 | tail -3; then
    OK_COUNT=$((OK_COUNT + 1))
    echo "    ok: crush" >&2
  else
    FAIL_COUNT=$((FAIL_COUNT + 1))
    FAILED+=("crush")
    echo "    WARN: crush install failed (continuing)" >&2
  fi
  ;;
esac

# goose-cli — install via Block's official script.
echo "==> installing goose-cli via upstream installer" >&2
if curl -fsSL https://github.com/block/goose/releases/latest/download/download_cli.sh |
  bash 2>&1 | tail -3; then
  OK_COUNT=$((OK_COUNT + 1))
  echo "    ok: goose-cli" >&2
else
  FAIL_COUNT=$((FAIL_COUNT + 1))
  FAILED+=("goose-cli")
  echo "    WARN: goose-cli install failed (continuing)" >&2
fi

# windsurf — x86_64-only direct download. Skipped on arm.
case "${arch}" in
x86_64 | amd64)
  echo "==> windsurf (x86_64 direct download): SKIPPED (no stable URL yet)" >&2
  ;;
*)
  echo "==> windsurf: SKIPPED on ${arch}" >&2
  ;;
esac

echo "==> install-agents-ubuntu: ${OK_COUNT} installed, ${FAIL_COUNT} failed" >&2
if ((FAIL_COUNT > 0)); then
  echo "    failed: ${FAILED[*]}" >&2
fi

# Exit success even when some failed — the layer is usable for the
# agents that did install; the consumer verifies via the layer-2.5
# probe.
exit 0
