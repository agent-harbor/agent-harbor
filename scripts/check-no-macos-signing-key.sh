#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Fails when a release signing credential is on this runner. release.yml's
# build-macos runs it right before the credentials are prepared and right after
# they are removed (specs/Packaging.md, "What a dry run may write"). It looks
# where that job writes them, and where it wrote the notarization key before
# that key moved to the job's own directory. It prints paths only and reads no
# file.
#
# Usage: scripts/check-no-macos-signing-key.sh

set -euo pipefail

temp="${RUNNER_TEMP:-/tmp}"
found=0
for path in \
  "$temp/codesign" \
  "$temp/signing-profiles/AgentHarbor.provisionprofile" \
  "$temp/signing-profiles/AgentHarborFS.provisionprofile" \
  "$temp/notary/AuthKey.p8" \
  "$HOME/private_keys/AuthKey.p8"; do
  if [[ -e "$path" || -L "$path" ]]; then
    echo "::error::a signing credential is on the runner: $path"
    found=1
  fi
done
[[ $found -eq 0 ]] || exit 1
echo "No signing credential is on the runner."
