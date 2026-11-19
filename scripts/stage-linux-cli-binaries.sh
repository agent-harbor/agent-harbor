#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Cargo may build outside the checkout. electron-builder consumes fixed staging
# paths; the Background Process additionally needs its complete GTK/Skia runtime,
# which it gets from the portable Nix output (nix/linux-background.nix) for the
# build channel this build selects (specs/Local-State-Channels.md § Build
# channels), so it agrees with the channel of every other bundled binary.
# `oq` is the bundled Org query/schema CLI, built beside the cargo outputs by
# scripts/build-oq-from-cargo-lock.py at Cargo.lock's org-query pin.
# `ah-mcp-connector` is the built-in SaaS connector server, which the Connector
# Tool Gateway starts only from beside `ah` (decision S,
# specs/Department-SaaS-Connectors.md § The connector server).
#
# Usage: stage-linux-cli-binaries.sh <x64|arm64> [--print-derivation|--background-only]
# --print-derivation prints the selected helper output and its .drv without
# building or copying anything, and without requiring Cargo outputs.
# --background-only stages the Background Process alone and neither requires
# nor copies Cargo outputs: `build-electron-linux-x64` stages every CLI binary
# from the portable Nix outputs instead (scripts/stage-electron-linux-portable-cli.sh),
# so it runs no Cargo build (BPP-M2m).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
architecture="${1:?usage: stage-linux-cli-binaries.sh <x64|arm64> [--print-derivation|--background-only]}"
case "${2:-}" in
"") mode=stage ;;
--print-derivation) mode=inspect ;;
--background-only) mode=background ;;
*)
  echo "Usage: $0 <x64|arm64> [--print-derivation|--background-only]" >&2
  exit 2
  ;;
esac
[[ $# -le 2 ]] || {
  echo "Unexpected extra arguments" >&2
  exit 2
}
case "$architecture" in
x64)
  system=x86_64-linux
  target=x86_64-unknown-linux-gnu
  ;;
arm64)
  system=aarch64-linux
  target=aarch64-unknown-linux-gnu
  ;;
*)
  echo "Unsupported Linux architecture: $architecture" >&2
  exit 1
  ;;
esac

case "${AH_BUILD_CHANNEL-dev}" in
dev) channel_suffix="" ;;
release) channel_suffix=-release ;;
*)
  echo "Unsupported AH_BUILD_CHANNEL: ${AH_BUILD_CHANNEL}" >&2
  exit 2
  ;;
esac
attribute="ah-background-portable$channel_suffix"

if [[ "$mode" == inspect ]]; then
  printf '%s\t%s\n' "$attribute" "$(nix eval --raw ".#packages.$system.$attribute.drvPath")"
  exit 0
fi

source_dir="${CARGO_TARGET_DIR:-$root/target}/$target/release"
destination="$root/target/$target/release"
if [[ "$mode" == stage ]]; then
  for binary in ah ah-fs-snapshots-daemon ah-mcp-connector llm-api-proxy oq; do
    if [[ ! -x "$source_dir/$binary" ]]; then
      echo "Missing executable Cargo output: $source_dir/$binary" >&2
      exit 1
    fi
  done
fi

# Verify and stage the helper before replacing any earlier CLI output.
# Rooted until this script exits: a later Nix command on the host can collect an
# unrooted output while the staging below still reads it.
# shellcheck source=lib/nix-gc-roots.sh
source "$root/scripts/lib/nix-gc-roots.sh"
ah_nix_gc_roots_begin
package="$(ah_nix_build_rooted "$attribute" ".#packages.$system.$attribute")"
python3 "$root/scripts/linux-background-package.py" stage --package "$package" \
  --arch "$architecture" --destination "$root/target/electron-linux/$architecture/ah-background"

[[ "$mode" == background ]] && exit 0

mkdir -p "$destination"
for binary in ah ah-fs-snapshots-daemon ah-mcp-connector llm-api-proxy oq; do
  if [[ ! "$source_dir/$binary" -ef "$destination/$binary" ]]; then
    cp -f "$source_dir/$binary" "$destination/$binary"
  fi
done
