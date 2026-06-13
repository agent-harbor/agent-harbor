#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC5 in-VM bootstrap for the `ah-macos-agent-harbor` Layer-3 image.
#
# Runs INSIDE the guest as `admin`, invoked by the `ah vm build`
# RecipeDriver (see crates/ah-vm-recipe/src/driver.rs). The host share
# declared by .ah/vm-recipe.toml's `[[stage.share]] tag = "host-ah"`
# surfaces under /Volumes/My Shared Files/host-ah on macOS guests.
#
# Scope is intentionally narrow (SC5 — working demo image only):
#   * clone agent-harbor from the host share
#   * init the `platform` submodule via file:// (rewritten to the share)
#   * sanity-check that `ah --version` works
#   * probe for agent CLIs (codex/claude/cursor-cli); warn if missing
# Out of scope (deferred to later milestones): nix-develop warmup,
# FSKit extension build/sign, rust test-binary build, ZFS/Btrfs setup.

set -euo pipefail

# Tart's non-interactive ssh exec lands with the bare default macOS
# PATH `/usr/bin:/bin:/usr/sbin:/sbin` — /usr/local/bin (where the AH
# base image installs `ah` per Cloud-VM-Base-Images.md §3 and where
# the agentic toolchain symlinks live) is NOT on it. Prepend it so
# `command -v ah` / `command -v codex` works without callers having
# to set PATH themselves.
export PATH="/usr/local/bin:$PATH"

SHARE="/Volumes/My Shared Files/host-ah"
REPO_DIR="$HOME/agent-harbor"

echo "==> [SC5 bootstrap] starting on $(hostname) as $(id -un)" >&2

# 1. Verify the host share is mounted.
if [[ ! -d "$SHARE/.git" ]]; then
  echo "FAIL: host share not mounted at '$SHARE' (no .git directory found)" >&2
  exit 2
fi

# 2. Clone (or fast-forward) the repo from the host share.
if [[ ! -d "$REPO_DIR/.git" ]]; then
  echo ">>> cloning agent-harbor from host share -> $REPO_DIR" >&2
  rm -rf "$REPO_DIR"
  git clone "$SHARE" "$REPO_DIR"
else
  echo ">>> repo already present; fetching + hard-resetting to host HEAD" >&2
  git -C "$REPO_DIR" fetch "$SHARE"
  git -C "$REPO_DIR" reset --hard FETCH_HEAD
fi

# 3. Initialize submodules with file:// protocol allowed. The `platform`
# submodule is private on github.com so rewrite its URL to the share.
echo ">>> initializing submodules (platform via share)" >&2
git -C "$REPO_DIR" config submodule.platform.url "$SHARE/platform"
git -C "$REPO_DIR" -c protocol.file.allow=always \
  submodule update --init --recursive 2>&1 | tail -5 || true

# 4. Sanity-check that `ah --version` runs (base image MUST ship it).
if ! command -v ah >/dev/null 2>&1; then
  echo "FAIL: 'ah' not on PATH; the AH base image MUST install it" >&2
  exit 3
fi
AH_BIN="$(command -v ah)"
echo ">>> ah binary: $AH_BIN" >&2
ah --version >&2

# 5. SC6: install codex from the per-stage tempdir if the driver scp'd it.
# The recipe's `[[stage.host_file]] dest = "/tmp/codex"` lands the
# host's `codex` binary here. Per the spec the agentic toolchain
# belongs to the Layer-2 AH base; the LR3 dev base lacks it, so we
# bake it into the Layer-3 image at this point.
if [[ -f /tmp/codex ]]; then
  echo ">>> SC6: installing codex from /tmp/codex -> /usr/local/bin/codex" >&2
  sudo install -m 0755 /tmp/codex /usr/local/bin/codex
  rm -f /tmp/codex
fi

# 6. Probe for agentic CLIs. Spec §3 says base image SHOULD have them,
# but the LR3 dev image (`ah-test-runner-macos-v2`) does NOT — warn
# only so the demo image still builds against the dev base.
for tool in codex claude cursor-cli; do
  if command -v "$tool" >/dev/null 2>&1; then
    echo ">>> $tool: $(command -v "$tool")" >&2
  else
    echo "WARN: $tool not on PATH (expected on full AH base image)" >&2
  fi
done

# 7. Summary.
REPO_SIZE="$(du -sh "$REPO_DIR" 2>/dev/null | awk '{print $1}')"
REPO_SHA="$(git -C "$REPO_DIR" rev-parse --short HEAD)"
cat <<SUMMARY >&2
==> [SC5 bootstrap] done
    repo:    $REPO_DIR @ $REPO_SHA ($REPO_SIZE)
    ah:      $AH_BIN
    codex:   $(command -v codex || echo "(missing)")
    claude:  $(command -v claude || echo "(missing)")
SUMMARY
