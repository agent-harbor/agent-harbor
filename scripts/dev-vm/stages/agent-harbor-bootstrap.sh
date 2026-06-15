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
echo ">>> ah binary (from base image): $AH_BIN" >&2
ah --version >&2

# 4b. SC19: refresh the in-VM `ah` binary from the host's freshly-built
# `target/debug/ah` (mounted via the `host-ah` share) when present.
# Without this, the Layer-3 image inherits whatever `ah` the Layer-2
# base baked weeks ago — and the in-VM ExecuteAgent dispatcher path
# routinely lags the host CLI's wire protocol. Sourcing from
# `target/debug/ah` makes the host's local build the source of truth
# for the in-VM daemon, so a `cargo build -p ah-cli && ah vm rebuild`
# cycle reliably rolls the in-VM binary forward.
HOST_AH="$SHARE/target/debug/ah"
if [[ -x "$HOST_AH" ]]; then
  BAKED_AH_VER="$(ah --version 2>/dev/null || echo unknown)"
  echo ">>> SC19: installing host build of ah from $HOST_AH (baked was: $BAKED_AH_VER)" >&2
  sudo install -m 0755 "$HOST_AH" /usr/local/bin/ah
  # The host's debug binary is dyld-linked to nix-store libiconv that
  # doesn't exist in the VM; rewrite the install_name to the standard
  # `/usr/lib/libiconv.2.dylib` (resolved from dyld's shared cache on
  # macOS 11+) so the binary can actually run inside the VM. This is
  # idempotent — install_name_tool no-ops when the input string isn't
  # present in the binary's load commands.
  NIX_ICONV="$(otool -L /usr/local/bin/ah 2>/dev/null | awk '/libiconv.2.dylib/ {print $1; exit}')"
  if [[ -n "$NIX_ICONV" && "$NIX_ICONV" == /nix/store/* ]]; then
    echo ">>> SC19: rewriting libiconv install_name $NIX_ICONV -> /usr/lib/libiconv.2.dylib" >&2
    sudo install_name_tool -change "$NIX_ICONV" /usr/lib/libiconv.2.dylib /usr/local/bin/ah
    sudo codesign --remove-signature /usr/local/bin/ah 2>/dev/null || true
    sudo codesign --force --sign - /usr/local/bin/ah
  fi
  AH_BIN="/usr/local/bin/ah"
  ah --version >&2
else
  echo "WARN: host-side target/debug/ah missing; keeping base-image binary" >&2
fi

# 4c. SC19: also stage a world-readable mirror of the repo under
# /var/lib/ah/agent-harbor so the `ah-enroll`-uid in-VM agent (whose
# default cwd cannot enter `/Users/admin/agent-harbor` due to that
# directory's restrictive ACL) has a git working copy it can `cd` into
# for `ah codex --cwd /var/lib/ah/agent-harbor` and for `GET
# /sessions/{id}/diff` to walk a real `git diff HEAD`. Keep it owned
# by `admin` so the LaunchDaemon-bootstrapped clone stays trivially
# updatable; just make the tree readable/executable to everyone.
SHARED_REPO=/var/lib/ah/agent-harbor
if [[ ! -d "$SHARED_REPO/.git" ]]; then
  echo ">>> SC19: cloning a world-readable repo mirror at $SHARED_REPO" >&2
  sudo mkdir -p "$SHARED_REPO"
  sudo chown "$(id -un):staff" "$SHARED_REPO"
  git clone "$REPO_DIR" "$SHARED_REPO"
else
  echo ">>> SC19: refreshing $SHARED_REPO from local clone" >&2
  git -C "$SHARED_REPO" fetch "$REPO_DIR" || true
  git -C "$SHARED_REPO" reset --hard FETCH_HEAD || true
fi
# Octal 0755 throughout so ah-enroll (or any other uid) can traverse +
# read the working tree.  Leave .git intact so future fetches still
# work as admin.
sudo chmod -R a+rX "$SHARED_REPO" 2>/dev/null || true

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
