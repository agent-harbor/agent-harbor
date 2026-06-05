#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Publish a locally-built Tart image to ghcr.io/agent-harbor/<image>.
#
# Used by both:
#   1. The .github/workflows/build-and-push-ah-base-images.yml workflow
#      (token comes from actions/create-github-app-token@v2).
#   2. The `just publish-base-image` Justfile target (token comes from
#      scripts/mint-app-installation-token.sh).
#
# Auth: caller provides a GitHub App installation access token via
# --token-file <path> or --token-stdin. Token is piped to
# `tart login --password-stdin` so it never appears in argv/env/process
# listings. Logout fires unconditionally on EXIT (success OR failure).
#
# Usage:
#   publish-base-image.sh <local-image> <remote-ref> \
#     (--token-file <path> | --token-stdin) \
#     [--also-tag <remote-ref> ...]
#
# Example (single tag):
#   publish-base-image.sh ah-macos-tahoe \
#     ghcr.io/agent-harbor/macos-tahoe:v0.1.0 \
#     --token-file /tmp/ghcr.tok
#
# Example (also push :latest):
#   echo "$TOKEN" | publish-base-image.sh ah-macos-tahoe \
#     ghcr.io/agent-harbor/macos-tahoe:v0.1.0 --token-stdin \
#     --also-tag ghcr.io/agent-harbor/macos-tahoe:latest

set -euo pipefail

usage() {
  sed -n '4,29p' "$0" >&2
  exit "${1:-2}"
}

if [[ $# -lt 2 ]]; then
  usage
fi

local_image="$1"
shift
primary_remote="$1"
shift

# Parse remaining flags
token=""
token_source=""
also_tags=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --token-file)
      [[ -f "$2" ]] || { echo "error: --token-file '$2' not readable" >&2; exit 1; }
      token="$(cat "$2")"
      token_source="file:$2"
      shift 2
      ;;
    --token-stdin)
      token="$(cat)"
      token_source="stdin"
      shift
      ;;
    --also-tag)
      also_tags+=("$2")
      shift 2
      ;;
    -h|--help)
      usage 0
      ;;
    *)
      echo "error: unknown flag '$1'" >&2
      usage
      ;;
  esac
done

if [[ -z "$token" ]]; then
  echo "error: provide a GitHub App installation token via --token-file or --token-stdin" >&2
  exit 1
fi

if ! command -v tart >/dev/null 2>&1; then
  echo "error: tart not on PATH (Apple-Silicon-only). Install via Homebrew or run on a macOS arm runner." >&2
  exit 1
fi

# Sanity-check that the local image actually exists before we authenticate.
if ! tart list 2>/dev/null | grep -qE "^local[[:space:]]+${local_image}[[:space:]]"; then
  echo "error: local image '${local_image}' not in 'tart list'." >&2
  echo "Available local images:" >&2
  tart list 2>/dev/null | awk '$1 == "local" {print "  " $2}' >&2
  exit 1
fi

# Ensure logout fires on any exit, so a failed push doesn't leave cached
# GHCR creds on the host. Idempotent.
trap 'tart logout ghcr.io 2>/dev/null || true' EXIT HUP INT TERM

# x-access-token is the canonical username for GitHub App installation
# tokens (also accepts the App slug; the former is more portable).
echo ">>> Logging into ghcr.io (token source: $token_source)..."
printf '%s' "$token" | tart login ghcr.io --username x-access-token --password-stdin

# Push the primary tag first; if it fails, abort before pushing any
# also-tag aliases (so we don't get into a state where :latest points at
# a manifest the operator never confirmed they wanted).
echo ">>> Pushing $local_image -> $primary_remote ..."
tart push "$local_image" "$primary_remote"

for also in "${also_tags[@]}"; do
  echo ">>> Pushing $local_image -> $also (also-tag) ..."
  tart push "$local_image" "$also"
done

echo ">>> Done. Pushed:"
echo "  $primary_remote"
for also in "${also_tags[@]}"; do
  echo "  $also"
done
