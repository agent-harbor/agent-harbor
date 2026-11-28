#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stage the Electron app tree the nFPM agent-harbor package carries, with the
# app's copies of the CLI replaced by links to the package's own payload.
#
# electron-builder's linux-unpacked tree carries the CLI in resources/cli/
# (ah, ah-fs-snapshots-daemon, llm-api-proxy, oq, ah-mcp-connector), and the
# nFPM agent-harbor package carries the same binaries, from the same Nix
# derivations, in usr/lib/agent-harbor/pkg/<version>/bin/. Shipping both put
# every CLI binary in the package twice: 304 MB of v0.6.17's 500 MB payload
# was the second copy. In the nFPM package the app's copy is a relative link
# to the payload's bin/ instead (BPP-M2p size follow-up, specs/Packaging.md
# § 2. Native Packages via nfpm). The AppImage, DMG and MSI keep their own
# copy: they have no payload bin/ beside the app.
#
# The link is relative so that it holds wherever the payload is: in the
# package-source directory usr/lib/agent-harbor/pkg/<version>/ and in each
# activated copy /var/lib/agent-harbor/versions/<version>/, which
# packaging/nfpm/scripts/postinstall.sh makes with `cp -a` (links kept). The
# app is mapped to <payload>/opt/agent-harbor/electron/
# (packaging/nfpm/agent-harbor.yaml), so resources/cli/ is five levels below
# the payload root.
#
# The source tree is not changed: it is the tree whose digests the
# electron-linux-x64-app manifest records (scripts/electron-linux-app-artifact.py),
# and `verify-unified` checks the packages against those digests by following
# these links into the package's bin/.
#
# Usage:
#   scripts/stage-nfpm-electron-tree.sh <source-app> <destination> <name>...
#
#   <source-app>   electron-builder's linux-unpacked (or linux-arm64-unpacked)
#   <destination>  a directory that must not exist yet; the staged copy
#   <name>...      the agent-harbor package's own bin/ payloads; each one the
#                  app carries in resources/cli/ becomes a link. `ah` must be
#                  among them and in the app.
#
# Exit status: 0 staged, 1 refused (nothing is left at <destination>), 2 usage.

set -euo pipefail

# From <payload>/opt/agent-harbor/electron/resources/cli/ to <payload>/bin/.
readonly CLI_TO_PAYLOAD_BIN="../../../../../bin"

usage() {
  echo "Usage: $0 <source-app> <destination> <name>..." >&2
  exit 2
}

[[ $# -ge 3 ]] || usage
source_app="$1"
destination="$2"
shift 2

fail() {
  echo "stage-nfpm-electron-tree: $*" >&2
  exit 1
}

[[ -d "$source_app" && ! -L "$source_app" ]] || fail "not a directory: ${source_app}"
[[ ! -e "$destination" && ! -L "$destination" ]] || fail "the destination exists: ${destination}"
[[ -f "${source_app}/resources/cli/ah" && ! -L "${source_app}/resources/cli/ah" ]] ||
  fail "the app has no regular file resources/cli/ah: ${source_app}"
saw_ah=false
for name in "$@"; do
  # A payload name is one file name: no directory part, no `.` or `..`.
  [[ -n "$name" && "$name" != */* && "$name" != . && "$name" != .. ]] || fail "not a file name: '${name}'"
  [[ "$name" == ah ]] && saw_ah=true
done
$saw_ah || fail "the names do not include ah"

mkdir -p "$(dirname -- "$destination")"
# Copy-on-write where the filesystem has it (cp(1) --reflink=auto), and a
# plain copy elsewhere; -a keeps the modes and the app's own links. The copy
# is made beside the destination and renamed into place, so a refusal or an
# interruption never leaves a half-staged tree at <destination>.
staging="$(mktemp -d "${destination}.staging.XXXXXX")"
trap 'rm -rf -- "${staging:?}"' EXIT
cp -a --reflink=auto -- "${source_app}/." "${staging}/"

for name in "$@"; do
  copy="${staging}/resources/cli/${name}"
  if [[ -L "$copy" ]]; then
    fail "resources/cli/${name} is already a link in ${source_app}"
  fi
  [[ -e "$copy" ]] || continue
  [[ -f "$copy" ]] || fail "resources/cli/${name} is not a regular file in ${source_app}"
  rm -f -- "$copy"
  ln -s -- "${CLI_TO_PAYLOAD_BIN}/${name}" "$copy"
  echo "stage-nfpm-electron-tree: resources/cli/${name} -> ${CLI_TO_PAYLOAD_BIN}/${name}"
done

mv -T -- "$staging" "$destination"
trap - EXIT
