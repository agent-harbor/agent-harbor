#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "macOS code signing preflight only runs on Darwin" >&2
  exit 1
fi

if [[ "${SKIP_CODESIGN:-}" == "1" ]]; then
  echo "SKIP_CODESIGN=1, skipping macOS code signing preflight"
  exit 0
fi

keychain="${CODESIGN_KEYCHAIN:-}"
identity="${CODESIGN_IDENTITY:-${CSC_NAME:-}}"

if [[ -n "$keychain" ]]; then
  if [[ -n "${CODESIGN_KEYCHAIN_PASSWORD:-}" ]]; then
    /usr/bin/security unlock-keychain -p "$CODESIGN_KEYCHAIN_PASSWORD" "$keychain"
    /usr/bin/security set-key-partition-list \
      -S apple-tool:,apple:,codesign: \
      -s \
      -k "$CODESIGN_KEYCHAIN_PASSWORD" \
      "$keychain"
  fi
  /usr/bin/security list-keychains -d user -s "$keychain" /Library/Keychains/System.keychain
fi

if [[ -z "$identity" ]]; then
  security_args=(find-identity -v -p codesigning)
  if [[ -n "$keychain" ]]; then
    security_args+=("$keychain")
  fi
  identities=$(/usr/bin/security "${security_args[@]}" 2>/dev/null || true)
  identity=$(printf '%s\n' "$identities" | awk '/"Apple Development:/ { print $2; exit }')
fi

if [[ -z "$identity" ]]; then
  cat >&2 <<'MSG'
No macOS signing identity found.

Run `just user-setup` or set CODESIGN_IDENTITY/CSC_NAME. Use SKIP_CODESIGN=1
only when a later release step signs the complete app bundle.
MSG
  exit 1
fi

tmp_dir=$(mktemp -d /tmp/agent-harbor-codesign-preflight.XXXXXX)
trap 'rm -rf "$tmp_dir"' EXIT
probe="$tmp_dir/codesign-probe"
log="$tmp_dir/codesign.log"
cp /bin/echo "$probe"

codesign_args=(--force --sign "$identity")
if [[ -n "$keychain" ]]; then
  codesign_args+=(--keychain "$keychain")
fi
codesign_args+=(--options runtime "$probe")

if /usr/bin/codesign "${codesign_args[@]}" >"$log" 2>&1; then
  echo "macOS code signing preflight passed: $identity"
  exit 0
fi

cat >&2 <<MSG
Signing identity '$identity' is present but cannot sign binaries.

On local machines this usually means the login keychain is locked or the
private key ACL does not allow non-interactive /usr/bin/codesign access.

Fix one of these before running deploy recipes:
  - Unlock the login keychain in Keychain Access or with security unlock-keychain
  - For CI/build keychains, set CODESIGN_KEYCHAIN and CODESIGN_KEYCHAIN_PASSWORD
  - Re-run just user-setup after fixing keychain access

codesign output:
MSG
sed 's/^/  /' "$log" >&2
exit 1
