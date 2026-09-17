#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words lsregister initialised pluginkit fskit fskitd lsregister
#
# Stage 2 — Project layer.
#
# Per-(flake.lock + Cargo.lock + extension sources + deploy recipes)
# setup that's stable for weeks:
#   * Clone agent-harbor from the host share into ~/agent-harbor
#   * Submodule init with file:// protocol allowed
#   * Pre-warm `nix develop` (codex builds from source if not cached)
#   * Build + sign FSKit extension via `just deploy-fskit-extension-dev`
#     (using the codesign-shim from Stage 1)
#   * `open /Applications/Agent Harbor.app` to trigger pluginkit
#     registration of the FSKit extension
#   * Create test filesystems (Btrfs loop, FUSE mount, etc.)
#   * Start ah-fs-snapshots-daemon
#   * `just build-rust-test-binaries` to populate every helper bin the
#     workspace tests expect on disk
#
# Invoked with: WORK_VM, IP.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/vm-exec.sh
source "$SCRIPT_DIR/lib/vm-exec.sh"

WORK_VM="${1:?usage: stage2-project.sh <vm-name> <ip>}"
IP="${2:?usage: stage2-project.sh <vm-name> <ip>}"

SHARE_NAME="${TART_SHARE_NAME:-host-ah}"
PROFILE_NAME="${APPLE_PROVISIONING_PROFILE:-Agent_Harbor_Development}"
APPLE_TEAM="${APPLE_DEVELOPMENT_TEAM:-22N368X833}"

echo "==> Stage 2 (project) on $WORK_VM @ $IP" >&2

# ── 2.1 Clone repo from host share ───────────────────────────────────────
vm_ssh "$IP" "if [[ ! -d \$HOME/agent-harbor/.git ]]; then
    rm -rf \$HOME/agent-harbor
    git clone '/Volumes/My Shared Files/$SHARE_NAME' \$HOME/agent-harbor
  else
    cd \$HOME/agent-harbor && git fetch '/Volumes/My Shared Files/$SHARE_NAME' && git reset --hard FETCH_HEAD
  fi"

# ── 2.2 Submodule init (file:// protocol must be explicitly allowed) ─────
vm_ssh "$IP" "cd \$HOME/agent-harbor
  # Rewrite the platform submodule URL to point at the host share so
  # the in-VM clone doesn't try to fetch from github.com (private repo;
  # no credentials in VM).
  git config submodule.platform.url '/Volumes/My Shared Files/$SHARE_NAME/platform'
  git -c protocol.file.allow=always submodule update --init --recursive platform 2>&1 | tail -3"

# ── 2.2b Clone agent-harbor/nixpkgs fork at ~/nixpkgs ───────────────────
# The `nixpkgs_package_exports_same_activation_contract` test in ah-cli
# needs the agent-harbor fork of nixpkgs at the repo's parent (~/nixpkgs).
# Shallow clone of the agent-harbor branch is enough — the test reads
# package metadata, not full history.
vm_ssh "$IP" 'if [[ ! -d "$HOME/nixpkgs/.git" ]]; then
  echo ">>> Cloning agent-harbor/nixpkgs fork (~50k files; takes ~60s)..."
  git clone --depth=10 --branch=agent-harbor \
    https://github.com/agent-harbor/nixpkgs.git "$HOME/nixpkgs" 2>&1 | tail -3
fi'

# ── 2.3 Pre-warm `nix develop` ───────────────────────────────────────────
# First run rebuilds codex (~20-30 min if not cached) and downloads
# the full dev-shell closure. Subsequent stages benefit from the warm
# cache.
echo ">>> Pre-warming nix develop (this may take ~20 min on cold cache)..." >&2
vm_run_resilient "$IP" "stage2-nix-develop-warmup" \
  "cd \$HOME/agent-harbor && \
   source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
   nix develop --command true"

# ── 2.4 Deploy FSKit extension ───────────────────────────────────────────
# Uses the codesign-shim from Stage 1 (PATH prepended) and the
# AH_CODESIGN_P12* env vars the shim consumes.
#
# Triple-nested escaping (outer ssh + bash -c + inline literal command)
# was unreliable, so we materialize a wrapper script on the host with
# variables pre-substituted, scp it to the VM, then exec it via the
# resilient launcher. This keeps quoting straightforward.
echo ">>> Deploying FSKit extension..." >&2
DEPLOY_SCRIPT_HOST=$(mktemp -t stage2-deploy-fskit-XXXXXX.sh)
cat >"$DEPLOY_SCRIPT_HOST" <<EOF_DEPLOY
#!/usr/bin/env bash
set -e
cd "\$HOME/agent-harbor"
source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh

# Re-create the codesign-shim + p12 password file if the snapshot of
# Stage 1 lost them (see scripts/dev-vm/lib/tart.sh sync notes).
if [[ ! -x "\$HOME/codesign-shim/codesign" || ! -f "\$HOME/.ah-codesign-p12-password" ]]; then
  echo ">>> codesign-shim or p12 password missing on this VM; cannot recover here"
  echo "    (Stage 1 must have produced them, but the snapshot was incomplete.)"
  exit 11
fi

export PATH="\$HOME/codesign-shim:\$PATH"
# Values pre-substituted by host heredoc; single-quote wrappers
# protect against spaces/parens/etc. in CSC_NAME.
export CODESIGN_IDENTITY='${CODESIGN_IDENTITY:?must be set}'
export CSC_NAME='${CSC_NAME:-Apple Development}'
export APPLE_DEVELOPMENT_TEAM='$APPLE_TEAM'
export AH_CODESIGN_P12=/tmp/apple-dev.p12
export AH_CODESIGN_P12_PASSWORD="\$(cat \$HOME/.ah-codesign-p12-password)"

# The deploy recipe ends with 'cargo run -- system enable-extensions'
# which links ah-cli + fuser, which in turn needs the macfuse-stubs
# .pc file. Without this, deploy fails partway with
#   The system library 'fuse' required by crate 'fuser' was not found.
STUBS=\$(nix build --no-link --print-out-paths nixpkgs#macfuse-stubs)
export PKG_CONFIG_PATH_FOR_TARGET="\$STUBS/lib/pkgconfig:\${PKG_CONFIG_PATH_FOR_TARGET:-}"

# 'just deploy-fskit-extension-dev' ends with 'cargo run -- system
# enable-extensions' which can fail in headless SSH (GUI auth). Our
# Stage 2.5b step does the equivalent plist+SIGHUP write directly,
# so treat the deploy step's tail-failure as non-fatal.
nix develop --command just deploy-fskit-extension-dev || true
EOF_DEPLOY
chmod +x "$DEPLOY_SCRIPT_HOST"
vm_scp "$IP" "$DEPLOY_SCRIPT_HOST" /tmp/stage2-deploy-fskit.sh
vm_run_resilient "$IP" "stage2-deploy-fskit" "bash /tmp/stage2-deploy-fskit.sh"
rm -f "$DEPLOY_SCRIPT_HOST"

# ── 2.5 Trigger pluginkit registration ──────────────────────────────────
# `open` may fail to launch the app GUI in a headless SSH session, but
# LaunchServices still scans the bundle and registers the .appex as a
# pluginkit module. Re-running until pluginkit sees it (up to 30s).
echo ">>> Registering FSKit extension with pluginkit..." >&2
vm_ssh "$IP" "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister \
  -f '/Applications/Agent Harbor.app' 2>&1 | tail -3 || true
open '/Applications/Agent Harbor.app' 2>&1 | tail -3 || true"
for i in $(seq 1 15); do
  if vm_ssh "$IP" 'pluginkit -m -p com.apple.fskit.fsmodule 2>/dev/null' |
    grep -q 'com.agentharbor.AgentHarbor.AgentHarborFS'; then
    echo ">>> pluginkit registered AgentHarborFS extension" >&2
    break
  fi
  sleep 2
done

# ── 2.5b Activate FSKit extension via enabledModules.plist + SIGHUP ──────
# `just deploy-fskit-extension-dev` ends with `ah system enable-extensions`
# which does this. We repeat it here as a hook-belt because (a) the just
# recipe is `|| true`d above and may fail silently in headless SSH, and
# (b) the smoke test `agentharborfs_fskit_provider_matrix_runs_successfully`
# fails with "Module is disabled" if the plist isn't populated even when
# pluginkit registration succeeded.
echo ">>> Activating FSKit extension (writing enabledModules.plist + SIGHUP fskit_agent)..." >&2
vm_ssh "$IP" 'set -e
PLIST_DIR="$HOME/Library/Group Containers/group.com.apple.fskit.settings"
PLIST="$PLIST_DIR/enabledModules.plist"
mkdir -p "$PLIST_DIR"
if [[ ! -f "$PLIST" ]]; then
  plutil -create array "$PLIST"
fi
if ! plutil -convert json -o - "$PLIST" | grep -q "com.agentharbor.AgentHarbor.AgentHarborFS"; then
  plutil -insert 0 -string "com.agentharbor.AgentHarbor.AgentHarborFS" "$PLIST"
  echo "Added AgentHarborFS to enabledModules.plist"
else
  echo "AgentHarborFS already in enabledModules.plist"
fi
PID=$(pgrep fskit_agent || true)
if [[ -n "$PID" ]]; then
  kill -HUP "$PID"
  echo "Sent SIGHUP to fskit_agent pid=$PID"
fi
sleep 1'

# ── 2.6 Test filesystems + agentharborfs-daemon ───────────────────────────────
vm_ssh "$IP" 'if ! grep -q "^user_allow_other" /etc/fuse.conf 2>/dev/null; then
    echo "user_allow_other" | sudo tee -a /etc/fuse.conf >/dev/null
  fi' || true

vm_run_resilient "$IP" "stage2-create-test-fs" \
  "cd \$HOME/agent-harbor && \
   source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
   nix develop --command bash -c 'bash scripts/create-test-filesystems.sh' || true"

vm_run_resilient "$IP" "stage2-start-snapshots-daemon" \
  "cd \$HOME/agent-harbor && \
   source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
   nix develop --command bash -c 'bash scripts/start-ah-fs-snapshots-daemon.sh --no-build || bash scripts/start-ah-fs-snapshots-daemon.sh'"

# ── 2.7 yarn install (JS test harnesses) ────────────────────────────────
# Without this, every `ide-e2e-harness::*` and several `unified-e2e::*`
# tests fail with "Couldn't find the node_modules state file".
echo ">>> Running yarn install..." >&2
vm_run_resilient "$IP" "stage2-yarn-install" \
  "cd \$HOME/agent-harbor && \
   source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
   nix develop --command bash -c 'yarn install'"

# ── 2.8 Build helper test binaries ───────────────────────────────────────
echo ">>> Building rust test helper binaries..." >&2
vm_run_resilient "$IP" "stage2-build-test-bins" \
  "cd \$HOME/agent-harbor && \
   source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
   STUBS=\$(nix build --no-link --print-out-paths nixpkgs#macfuse-stubs) && \
   nix develop --command bash -c 'export PKG_CONFIG_PATH_FOR_TARGET=\$STUBS/lib/pkgconfig:\$PKG_CONFIG_PATH_FOR_TARGET; export CARGO_INCREMENTAL=0; just build-rust-test-binaries'"

# ── 2.9 Verification probe ───────────────────────────────────────────────
echo ">>> Stage 2 verification..." >&2
vm_ssh "$IP" 'set -e
TARGET_ROOT="${CARGO_TARGET_DIR:-$HOME/agent-harbor/target}"
# 1. Repo is checked out with submodule populated
test -d ~/agent-harbor/.git || { echo "FAIL: no repo"; exit 1; }
test -d ~/agent-harbor/platform/.git || test -f ~/agent-harbor/platform/.git || { echo "FAIL: platform submodule not initialised"; exit 1; }
# 2. FSKit extension shows up in pluginkit
pluginkit -m -p com.apple.fskit.fsmodule | grep -q "com.agentharbor.AgentHarbor.AgentHarborFS" \
  || { echo "FAIL: FSKit extension not in pluginkit"; exit 1; }
# 3. FSKit extension is enabled (not just registered)
plutil -convert json -o - "$HOME/Library/Group Containers/group.com.apple.fskit.settings/enabledModules.plist" \
  2>/dev/null | grep -q "com.agentharbor.AgentHarbor.AgentHarborFS" \
  || { echo "FAIL: FSKit extension not in enabledModules.plist"; exit 1; }
# 4. yarn install populated node_modules
test -f ~/agent-harbor/node_modules/.yarn-state.yml || { echo "FAIL: yarn install did not populate node_modules"; exit 1; }
# 5. Helper binaries built
test -x "$TARGET_ROOT/debug/agentharborfs-e2e-test-helper" || { echo "FAIL: no agentharborfs-e2e-test-helper"; exit 1; }
test -x "$TARGET_ROOT/debug/mock-tui-dashboard" || { echo "FAIL: no mock-tui-dashboard"; exit 1; }
# 6. ah-fs-snapshots-daemon is running
# ah-fs-snapshots-daemon is launched via sudo (not as a launchctl service),
# so probe for the process directly.
pgrep -f "ah-fs-snapshots-daemon --socket-path" >/dev/null || { echo "FAIL: snapshots daemon not running"; exit 1; }
echo "Stage 2 verification PASSED"' ||
  {
    echo "Stage 2 verification FAILED; not snapshotting" >&2
    exit 1
  }

echo "==> Stage 2 done." >&2
