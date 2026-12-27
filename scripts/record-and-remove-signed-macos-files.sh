#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# A release dry run's signed macOS files leave a record and nothing else
# (specs/Packaging.md, "What a dry run may write"): writes the DMG's checksum,
# the signature details of the DMG and the app, and the results of the job's
# checks to <record-dir>, then deletes the DMG and the signed app. The files
# are deleted even when the record cannot be written.
#
# Usage: scripts/record-and-remove-signed-macos-files.sh <record-dir>
# Environment: DMG_FILENAME, MAC_VERSION (from the job; either may be unset
# when the job failed early), SIGNATURES and FLEET_NAMES (step outcomes).

set -euo pipefail

record="${1:?usage: record-and-remove-signed-macos-files.sh <record-dir>}"
codesign="${AH_MACOS_CODESIGN_BIN:-/usr/bin/codesign}"

# The names the job builds: a plain file name and a plain version. Anything
# else would make the deletions below reach other files.
dmg="${DMG_FILENAME:-}"
version="${MAC_VERSION:-}"
[[ -z "$dmg" || "$dmg" =~ ^AgentHarbor-[A-Za-z0-9._+-]+\.dmg$ ]] || {
  echo "::error::unexpected DMG name: $dmg"
  exit 1
}
[[ -z "$version" || "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+[A-Za-z0-9.+-]*$ ]] || {
  echo "::error::unexpected version: $version"
  exit 1
}

signed=()
[[ -z "$dmg" ]] || signed+=("$dmg")
if [[ -n "$version" ]]; then
  for app in "electron-app/release/$version"/mac-*/"Agent Harbor.app"; do
    [[ ! -d "$app" ]] || signed+=("$app")
  done
fi

remove() {
  local path
  for path in ${signed[@]+"${signed[@]}"}; do
    rm -rf -- "${path:?}"
  done
}
trap remove EXIT

mkdir -p "$record"
{
  echo "commit: ${GITHUB_SHA:-unknown}"
  echo "signature check: ${SIGNATURES:-not run}"
  echo "fleet name check: ${FLEET_NAMES:-not run}"
} >"$record/verification.txt"
for path in ${signed[@]+"${signed[@]}"}; do
  [[ -e "$path" ]] || continue
  {
    echo
    echo "== $path"
    "$codesign" -dvv "$path" 2>&1 || echo "(no signature could be read)"
  } >>"$record/verification.txt"
done
if [[ -n "$dmg" && -f "$dmg" ]]; then
  shasum -a 256 -- "$dmg" >"$record/SHA256SUMS"
fi
cat "$record/verification.txt"
