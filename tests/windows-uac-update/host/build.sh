#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Builds the windows_uac_update host runner (uac_host) and runs its
# self-test (t_uac_prompt). The runner imports gosti (`vm_harness`) and
# GuiAssert (`gui_assert/ocr`) as libraries: point GOSTI_SRC and
# GUI_ASSERT_SRC at their checkouts' src/ directories (gosti at the revision
# flake.lock pins as `vm-harness`). gosti's std/re needs libpcre at link and
# run time; PCRE_LIB names its lib/ directory (default: nixpkgs' pcre).
#
# Usage: tests/windows-uac-update/host/build.sh <out-dir>
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${1:?usage: build.sh <out-dir>}"
: "${GOSTI_SRC:?GOSTI_SRC must name gosti's src/ directory}"
: "${GUI_ASSERT_SRC:?GUI_ASSERT_SRC must name GuiAssert's src/ directory}"
pcre="${PCRE_LIB:-$(nix build --no-link --print-out-paths nixpkgs#pcre.out)/lib}"
mkdir -p "$out"
nim c -r --hints:off --nimcache:"$out/nimcache-test" -o:"$out/t_uac_prompt" "$here/t_uac_prompt.nim"
nim c --hints:off --path:"$GOSTI_SRC" --path:"$GUI_ASSERT_SRC" --nimcache:"$out/nimcache" \
  --passL:"-L$pcre" --passL:"-Wl,-rpath,$pcre" -o:"$out/uac_host" "$here/uac_host.nim"
echo "$out/uac_host"
