#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Replace the x64 Electron CLI payload with its matching-channel portable Nix
# builds. Invoked through Just's Nix shell and authenticated platform wrapper.
# --print-derivations checks the same selection/source boundary without builds.
set -euo pipefail

case "${1:-}" in
"") mode=stage ;;
--print-derivations) mode=inspect ;;
*)
  echo "Usage: $0 [--print-derivations]" >&2
  exit 2
  ;;
esac
[[ $# -le 1 ]] || {
  echo "Unexpected extra arguments" >&2
  exit 2
}

case "${AH_BUILD_CHANNEL-dev}" in
dev) suffix= ;;
release) suffix=-release ;;
*)
  echo "Unsupported AH_BUILD_CHANNEL: ${AH_BUILD_CHANNEL}" >&2
  exit 2
  ;;
esac

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"
destination="$root/target/x86_64-unknown-linux-gnu/release"
# oq, the bundled Org query/schema CLI (`ah` names it in AH_OQ_BIN), links no
# Agent Harbor crate and so has no build channel: both channels ship
# `oq-portable`. `ah-mcp-connector`, the built-in SaaS connector server the
# Connector Tool Gateway starts only from beside `ah` (decision S), links none
# either and ships `ah-mcp-connector-portable` in both channels too.
binaries=(ah ah-fs-snapshots-daemon ah-mcp-connector llm-api-proxy oq)
outputs=()
if [[ "$mode" == stage ]]; then
  # The builds take hours between them and each may trigger an automatic garbage
  # collection, so every output stays rooted until the copy below has finished.
  # shellcheck source=lib/nix-gc-roots.sh
  source "$root/scripts/lib/nix-gc-roots.sh"
  ah_nix_gc_roots_begin
fi

for binary in "${binaries[@]}"; do
  attribute="${binary}-portable${suffix}"
  [[ "$binary" == oq || "$binary" == ah-mcp-connector ]] && attribute="${binary}-portable"
  if [[ "$mode" == inspect ]]; then
    derivation="$(nix eval --raw ".#${attribute}.drvPath")"
    printf '%s\t%s\n' "$attribute" "$derivation"
  else
    output="$(ah_nix_build_rooted "$attribute" ".#${attribute}")"
    [[ -x "$output/bin/$binary" ]] || {
      echo "Missing executable $output/bin/$binary" >&2
      exit 1
    }
    outputs+=("$output")
  fi
done

if [[ "$mode" == stage ]]; then
  # Resolve/build every required source before replacing any prior CLI output.
  mkdir -p "$destination"
  for index in "${!binaries[@]}"; do
    binary="${binaries[$index]}"
    cp -f "${outputs[$index]}/bin/$binary" "$destination/$binary"
    chmod +w "$destination/$binary"
  done
fi
