#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Ad-hoc self-sign the ah-es-observer binary, embedding the EndpointSecurity
# client entitlement. This is the SIP-off dev path from
# specs/Public/Static-Binary-Command-Interception.macOS.md (Tier 3): SIP-off
# accepts a self-vouched entitlement claim, so no Apple provisioning profile is
# needed — but the entitlement must still be embedded in the signature.
#
# Usage: sign-es-observer.sh <path-to-binary> [<entitlements.plist>]
#   Default entitlements: <crate>/entitlements/ah-es-observer.entitlements
#
# After signing, verify with:
#   codesign -d --entitlements :- <binary>
# which must contain `com.apple.developer.endpoint-security.client`.
set -euo pipefail

BIN="${1:?usage: sign-es-observer.sh <binary> [entitlements.plist]}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENTS="${2:-$SCRIPT_DIR/../entitlements/ah-es-observer.entitlements}"

if [[ ! -f "$BIN" ]]; then
  echo "sign-es-observer: binary not found: $BIN" >&2
  exit 1
fi
if [[ ! -f "$ENTS" ]]; then
  echo "sign-es-observer: entitlements not found: $ENTS" >&2
  exit 1
fi

# `--sign -` is the ad-hoc identity; `--force` re-signs in place.
codesign --force --sign - --entitlements "$ENTS" --options runtime "$BIN"

echo "sign-es-observer: signed $BIN with $ENTS"
echo "sign-es-observer: embedded entitlements:"
codesign -d --entitlements :- "$BIN" 2>/dev/null || true
