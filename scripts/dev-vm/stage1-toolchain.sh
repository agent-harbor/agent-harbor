#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stage 1 — Toolchain layer.
#
# Per-developer-machine setup that's mostly stable for months:
#   * APFS resize (matches disk-image bump done by `tart set --disk-size`)
#   * SSH pubkey for admin + agent users (via `tart exec`, since admin
#     password defaults to "admin" in cirruslabs base images)
#   * Determinate Nix install + admin trust (+ optional binary cache)
#   * Apple Dev cert + WWDR intermediate imported into login keychain
#   * codesign-shim that forwards to rcodesign (bypasses
#     errSecInternalComponent in SSH sessions)
#   * macfuse-stubs fetched + libfuse.2.dylib stub generated for
#     /usr/local/lib so cargo can link fuser without macFUSE installed
#   * Provisioning profile installed
#
# Invoked with: WORK_VM (the VM to mutate) and IP (its current address).
# Exits 0 on success; the orchestrator then snapshots WORK_VM.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/vm-exec.sh
source "$SCRIPT_DIR/lib/vm-exec.sh"
# shellcheck source=lib/cert-export.sh
source "$SCRIPT_DIR/lib/cert-export.sh"

WORK_VM="${1:?usage: stage1-toolchain.sh <vm-name> <ip>}"
IP="${2:?usage: stage1-toolchain.sh <vm-name> <ip>}"

# No public Agent Harbor binary cache exists (Cachix→Attic migration, then
# public-cache decommission). Set AH_CACHIX_URL/AH_CACHIX_KEY to opt into a
# private substituter; otherwise the guest builds from source / cache.nixos.org.
CACHIX_URL="${AH_CACHIX_URL:-}"
CACHIX_KEY="${AH_CACHIX_KEY:-}"

echo "==> Stage 1 (toolchain) on $WORK_VM @ $IP" >&2

# ── 1.1 APFS resize ───────────────────────────────────────────────────────
# tart set --disk-size grew the .img; APFS doesn't auto-grow.
# `disk1s2 0` = "use all remaining space"; tolerated if already at target.
vm_ssh "$IP" 'sudo diskutil apfs resizeContainer disk1s2 0 2>&1 | tail -3 || true'

# ── 1.2 SSH pubkey ────────────────────────────────────────────────────────
PUBKEY=$(cat "$VM_SSH_KEY.pub")
# Idempotent: append-if-missing for both admin and agent users. We use
# tart exec here because admin's only credential at first boot is its
# password ("admin"); once the pubkey is installed, vm_ssh is fine.
tart exec "$WORK_VM" sh -c "mkdir -p ~/.ssh && chmod 700 ~/.ssh
  grep -qF '$PUBKEY' ~/.ssh/authorized_keys 2>/dev/null || echo '$PUBKEY' >> ~/.ssh/authorized_keys
  chmod 600 ~/.ssh/authorized_keys
  sudo -n mkdir -p /Users/agent/.ssh
  echo '$PUBKEY' | sudo -n tee -a /Users/agent/.ssh/authorized_keys >/dev/null
  sudo -n chown -R agent:staff /Users/agent/.ssh
  sudo -n chmod 700 /Users/agent/.ssh
  sudo -n chmod 600 /Users/agent/.ssh/authorized_keys"

# ── 1.3 Determinate Nix ───────────────────────────────────────────────────
vm_ssh_long "$IP" 'if ! command -v nix >/dev/null 2>&1 && ! [ -d /nix/var/nix ]; then
    echo ">>> Installing Determinate Nix..."
    curl --proto "=https" --tlsv1.2 -sSf -L https://install.determinate.systems/nix \
      | sh -s -- install --determinate --no-confirm
  else
    echo ">>> Nix already installed"
  fi'

# ── 1.4 Nix trust for admin (+ optional binary cache) ─────────────────────
vm_ssh "$IP" "if ! grep -q 'added by scripts/dev-vm/stage1-toolchain.sh' /etc/nix/nix.custom.conf 2>/dev/null; then
    sudo tee -a /etc/nix/nix.custom.conf >/dev/null <<'EOF'

# Agent Harbor Nix config (added by scripts/dev-vm/stage1-toolchain.sh)
extra-trusted-users = admin
accept-flake-config = true
EOF
    sudo launchctl kickstart -k system/systems.determinate.nix-daemon 2>/dev/null || \
      sudo launchctl kickstart -k system/org.nixos.nix-daemon 2>/dev/null || true
    sleep 2
  fi"

# Optional binary cache — only when the operator supplies AH_CACHIX_URL.
if [[ -n "$CACHIX_URL" ]]; then
  vm_ssh "$IP" "if ! grep -q '$CACHIX_URL' /etc/nix/nix.custom.conf 2>/dev/null; then
      sudo tee -a /etc/nix/nix.custom.conf >/dev/null <<EOF

# Agent Harbor binary cache (added by scripts/dev-vm/stage1-toolchain.sh)
extra-substituters = $CACHIX_URL
extra-trusted-substituters = $CACHIX_URL
extra-trusted-public-keys = $CACHIX_KEY
EOF
      sudo launchctl kickstart -k system/systems.determinate.nix-daemon 2>/dev/null || \
        sudo launchctl kickstart -k system/org.nixos.nix-daemon 2>/dev/null || true
      sleep 2
    fi"
fi

# ── 1.5 Apple Dev cert + WWDR + provisioning profile ─────────────────────
echo ">>> Exporting single-identity .p12 from host login keychain..." >&2
export_single_identity_p12 >/dev/null
P12_PATH="${AH_DEV_VM_CERT_OUT_DIR:-/tmp/ah-dev-vm-cert-export}"
PROFILE_NAME="${APPLE_PROVISIONING_PROFILE:-Agent_Harbor_Development}"

echo ">>> Copying cert + profile + WWDR to VM..." >&2
vm_scp "$IP" "$P12_PATH/apple-dev.p12" /tmp/apple-dev.p12
vm_scp "$IP" "$P12_PATH/apple-dev.p12.password" /tmp/apple-dev.p12.password
vm_scp "$IP" "$P12_PATH/wwdr.cer" /tmp/wwdr.cer
vm_scp "$IP" "$P12_PATH/${PROFILE_NAME}.provisionprofile" "/tmp/${PROFILE_NAME}.provisionprofile"

# The login keychain is unlocked with admin's default password "admin"
# in cirruslabs base images. If you've changed it, set
# AH_VM_ADMIN_PASSWORD before running prepare.sh.
ADMIN_PW="${AH_VM_ADMIN_PASSWORD:-admin}"
printf '%s' "$ADMIN_PW" | vm_ssh "$IP" 'umask 077; cat > /tmp/ah-admin-password'
vm_ssh "$IP" "set -e
  LOGIN_KC=\$HOME/Library/Keychains/login.keychain-db
  ADMIN_PW_FILE=/tmp/ah-admin-password
  P12_PW_FILE=/tmp/apple-dev.p12.password
  security unlock-keychain -p \"\$(cat \"\$ADMIN_PW_FILE\")\" \$LOGIN_KC
  # Import is idempotent: SecKeychainItemImport reports 'already exists'
  # for duplicates, which we tolerate.
  security import /tmp/apple-dev.p12 -k \$LOGIN_KC \
    -P \"\$(cat \"\$P12_PW_FILE\")\" -T /usr/bin/codesign -T /usr/bin/security -A 2>&1 | tail -3 || true
  security set-key-partition-list -S apple-tool:,apple:,codesign: \
    -s -k \"\$(cat \"\$ADMIN_PW_FILE\")\" \$LOGIN_KC 2>&1 | tail -3
  security import /tmp/wwdr.cer -k \$LOGIN_KC 2>&1 | tail -3 || true
  mkdir -p \"\$HOME/Library/MobileDevice/Provisioning Profiles\"
  cp /tmp/${PROFILE_NAME}.provisionprofile \"\$HOME/Library/MobileDevice/Provisioning Profiles/\"
  install -m 600 \"\$P12_PW_FILE\" \"\$HOME/.ah-codesign-p12-password\"
  rm -f \"\$ADMIN_PW_FILE\" \"\$P12_PW_FILE\""

# ── 1.6 codesign-shim (rcodesign wrapper) ────────────────────────────────
# rcodesign is in the dev shell at /nix/store/<hash>-rcodesign-*. We
# resolve the storepath at install time so the shim doesn't need PATH
# manipulation.
RCODESIGN_PATH=$(vm_ssh "$IP" 'ls -d /nix/store/*rcodesign*/bin/rcodesign 2>/dev/null | head -1' || true)
if [[ -z "$RCODESIGN_PATH" ]]; then
  echo ">>> rcodesign not in /nix/store yet — fetching it..." >&2
  RCODESIGN_PATH=$(vm_ssh_long "$IP" \
    'source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
     nix build --no-link --print-out-paths nixpkgs#rcodesign')/bin/rcodesign
fi
echo ">>> rcodesign at $RCODESIGN_PATH" >&2

vm_ssh "$IP" "mkdir -p \$HOME/codesign-shim
cat > \$HOME/codesign-shim/codesign <<'SHIM'
#!/bin/bash
# Shim: translate \`codesign --force --sign IDENT [--entitlements E] [--options runtime] [--timestamp] [--deep] FILE\`
# into \`rcodesign sign [--code-signature-flags runtime] [--entitlements-xml-path E] FILE\`.
# Reads .p12 directly; bypasses macOS keychain framework (avoids
# errSecInternalComponent in SSH sessions).
set -e
P12=\${AH_CODESIGN_P12:-/tmp/apple-dev.p12}
P12PW=\${AH_CODESIGN_P12_PASSWORD:?must set AH_CODESIGN_P12_PASSWORD}
RCODESIGN=$RCODESIGN_PATH
entitlements=\"\"
opts_runtime=0
file=\"\"
verify_mode=\"\"
while [[ \$# -gt 0 ]]; do
  case \"\$1\" in
    --force) shift ;;
    --sign) shift 2 ;;
    --entitlements) entitlements=\"\$2\"; shift 2 ;;
    --options) [[ \"\$2\" == \"runtime\" ]] && opts_runtime=1; shift 2 ;;
    --timestamp|--timestamp=*) shift ;;
    --deep) shift ;;
    --keychain) shift 2 ;;
    --remove-signature) verify_mode=remove; shift ;;
    -dv|-d|-vv) verify_mode=verify; shift ;;
    -*) shift ;;
    *) file=\"\$1\"; shift ;;
  esac
done
if [[ \"\$verify_mode\" == \"verify\" ]]; then exec \$RCODESIGN print-signature-info \"\$file\"; fi
if [[ \"\$verify_mode\" == \"remove\" ]]; then exit 0; fi
args=(sign --p12-file \"\$P12\" --p12-password \"\$P12PW\")
[[ \"\$opts_runtime\" -eq 1 ]] && args+=(--code-signature-flags runtime)
[[ -n \"\$entitlements\" ]] && args+=(--entitlements-xml-path \"\$entitlements\")
args+=(\"\$file\")
exec \$RCODESIGN \"\${args[@]}\"
SHIM
chmod +x \$HOME/codesign-shim/codesign"

# ── 1.7 macfuse-stubs + /usr/local/lib/libfuse.2.dylib stub ──────────────
vm_ssh_long "$IP" 'source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
STUBS=$(nix build --no-link --print-out-paths nixpkgs#macfuse-stubs)
echo ">>> macfuse-stubs at $STUBS"

if [[ ! -f /usr/local/lib/libfuse.2.dylib ]] || [[ "$(file /usr/local/lib/libfuse.2.dylib | grep -c arm64)" -eq 0 ]]; then
  echo ">>> Generating /usr/local/lib/libfuse.2.dylib stub from .tbd symbol list..."
  TBD="$STUBS/lib/libfuse.2.tbd"
  # Extract exported _fuse_* / _cuse_* symbols
  grep -oE "_[a-z][a-zA-Z0-9_]+" "$TBD" | grep -E "^_(fuse|cuse)_" | sort -u | sed "s/^_//" > /tmp/libfuse_syms.txt
  {
    echo "int dummy(void) { return -1; }"
    while read -r sym; do
      echo "int $sym(void) { return -1; }"
    done < /tmp/libfuse_syms.txt
  } > /tmp/libfuse_stub.c
  clang -dynamiclib -arch arm64 \
    -install_name /usr/local/lib/libfuse.2.dylib \
    -o /tmp/libfuse.2.dylib /tmp/libfuse_stub.c
  sudo mkdir -p /usr/local/lib
  sudo cp /tmp/libfuse.2.dylib /usr/local/lib/libfuse.2.dylib
  echo ">>> Installed $(stat -f %z /usr/local/lib/libfuse.2.dylib) bytes of stub"
fi'

# ── 1.8 Verification probe ───────────────────────────────────────────────
echo ">>> Stage 1 verification..." >&2
vm_ssh_long "$IP" 'set -e
source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
# 1. Cert is recognised as codesigning-valid
security find-identity -v -p codesigning ~/Library/Keychains/login.keychain-db \
  | grep -q "'"${CODESIGN_IDENTITY_SHA1:-${CODESIGN_IDENTITY:-MISSING}}"'" \
  || { echo "FAIL: cert not codesigning-valid"; exit 1; }
# 2. codesign-shim is on disk + executable
test -x ~/codesign-shim/codesign || { echo "FAIL: no codesign-shim"; exit 1; }
# 3. libfuse stub exists
test -f /usr/local/lib/libfuse.2.dylib || { echo "FAIL: no libfuse stub"; exit 1; }
# 4. Nix custom config was written (admin trust + accept-flake-config)
grep -q "accept-flake-config = true" /etc/nix/nix.custom.conf || { echo "FAIL: nix custom config not written"; exit 1; }
echo "Stage 1 verification PASSED"' ||
  {
    echo "Stage 1 verification FAILED; not snapshotting" >&2
    exit 1
  }

echo "==> Stage 1 done." >&2
