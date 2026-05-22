#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Kickstart com.apple.filesystems.fskitd to clear the FSKit extension blacklist.
# Requires SIP to be disabled (launchctl kickstart of system daemons is blocked
# under SIP). When SIP is enabled we warn and continue rather than failing the
# deploy recipe.
set -euo pipefail

if csrutil status 2>/dev/null | grep -q "disabled"; then
  sudo /bin/launchctl kickstart -k system/com.apple.filesystems.fskitd ||
    echo "⚠️  Failed to kickstart fskitd (continuing anyway)"
else
  echo "⚠️  System Integrity Protection is enabled; skipping fskitd kickstart."
  echo "    (Disable SIP from Recovery Mode if you need to clear the extension blacklist.)"
fi
