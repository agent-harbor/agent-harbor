#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

readonly LOG_FILE="$(mktemp "${TMPDIR:-/tmp}/test-stage-homebrew-tap-release-assets.XXXXXX.log")"
readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEST_ROOT=""
TEST_STATUS=1

cleanup() {
  local exit_code=$?

  if [[ -n "$TEST_ROOT" && -d "$TEST_ROOT" ]]; then
    rm -rf "$TEST_ROOT"
  fi

  if [[ $TEST_STATUS -eq 0 && $exit_code -eq 0 ]]; then
    printf 'PASS: stage homebrew tap release assets\n' >&3
  else
    local log_size=0
    if [[ -f "$LOG_FILE" ]]; then
      log_size=$(wc -c <"$LOG_FILE")
    fi
    printf 'FAIL: stage homebrew tap release assets (log: %s, size: %s bytes)\n' "$LOG_FILE" "$log_size" >&3
  fi
}

exec 3>&1
exec >"$LOG_FILE" 2>&1
trap cleanup EXIT

TEST_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/test-stage-homebrew-tap-release-assets.dir.XXXXXX")"
REMOTE_REPO="${TEST_ROOT}/homebrew-tap.git"
SEED_REPO="${TEST_ROOT}/seed"
INSPECT_REPO="${TEST_ROOT}/inspect"
TARBALL_DIR="${TEST_ROOT}/dist"

git init --bare "$REMOTE_REPO"
git clone "$REMOTE_REPO" "$SEED_REPO"
git -C "$SEED_REPO" config user.name test
git -C "$SEED_REPO" config user.email test@example.com
cat >"$SEED_REPO/README.md" <<'EOF'
# homebrew-tap
EOF
mkdir -p "$SEED_REPO/.github/workflows"
cat >"$SEED_REPO/.github/workflows/publish.yml" <<'EOF'
name: publish
EOF
git -C "$SEED_REPO" add README.md .github/workflows/publish.yml
git -C "$SEED_REPO" commit -m "seed"
git -C "$SEED_REPO" branch -M main
git -C "$SEED_REPO" push origin main

mkdir -p "$TARBALL_DIR"
printf 'arm64-tarball\n' >"$TARBALL_DIR/ah-macos-arm64.tar.gz"
printf 'x86_64-tarball\n' >"$TARBALL_DIR/ah-macos-x86_64.tar.gz"

"$SCRIPT_DIR/stage-homebrew-tap-release-assets.sh" \
  --version 1.2.3 \
  --tarball-dir "$TARBALL_DIR" \
  --tap-repo "$REMOTE_REPO"

git clone --branch "release-assets/v1.2.3" "$REMOTE_REPO" "$INSPECT_REPO"

test -f "$INSPECT_REPO/.release-staging/ah-macos-arm64.tar.gz"
test -f "$INSPECT_REPO/.release-staging/ah-macos-x86_64.tar.gz"
test -f "$INSPECT_REPO/.release-staging/release.env"

ARM64_SHA_EXPECTED="$(sha256sum "$TARBALL_DIR/ah-macos-arm64.tar.gz" | awk '{print $1}')"
X86_64_SHA_EXPECTED="$(sha256sum "$TARBALL_DIR/ah-macos-x86_64.tar.gz" | awk '{print $1}')"

grep -q '^VERSION=1.2.3$' "$INSPECT_REPO/.release-staging/release.env"
grep -q '^RELEASE_TAG=v1.2.3$' "$INSPECT_REPO/.release-staging/release.env"
grep -q "^ARM64_SHA256=${ARM64_SHA_EXPECTED}$" "$INSPECT_REPO/.release-staging/release.env"
grep -q "^X86_64_SHA256=${X86_64_SHA_EXPECTED}$" "$INSPECT_REPO/.release-staging/release.env"

TEST_STATUS=0
