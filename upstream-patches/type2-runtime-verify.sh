#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verification shared by the AppImage/type2-runtime bundles in this directory
# (upstream-patches/type2-runtime-*/verify.sh call it). It runs the regression
# test that a bundle's own patch adds, taken out of the patch file itself,
# against:
#
#   patched     the runtime built from the bundle's base commit plus the
#               bundle's patch, and nothing else: it must pass (exit 0);
#   unpatched   the same build of the base commit alone: it must fail (exit 1),
#               which shows the test detects the bug;
#   release     optionally, upstream's own released runtime binary
#               (RELEASE_RUNTIME): it must fail too, which shows the bug is not
#               an artefact of our build.
#
# Both builds come from nix/appimage-runtime.nix (`mkRuntime`), our restatement
# of upstream's Makefile and build-runtime.sh, statically linked with nixpkgs'
# musl. Give PATCHED_RUNTIME and UNPATCHED_RUNTIME to test other builds (for
# example ones made with upstream's scripts/docker/build-with-docker.sh).
#
# Usage: upstream-patches/type2-runtime-verify.sh <bundle directory>
#
# Environment:
#   PATCHED_RUNTIME, UNPATCHED_RUNTIME  runtime binaries; built when unset
#   RELEASE_RUNTIME                     optional upstream release binary
#   ROUNDS                              rounds per kind for the teardown test
#                                       (default 100)
#   MKSQUASHFS                          mksquashfs (default: on PATH)
#
# The teardown test needs /dev/fuse and a setuid fusermount3 or fusermount on
# PATH (on NixOS, /run/wrappers/bin, which this script puts first).
#
# Exit status: 0 fixed (patched passes, unpatched and any release fail),
# 1 reproduced (the patched runtime fails its own test), 2 inconclusive (an
# input is missing, a test could not run, or the unfixed runtime passes, so
# the test proves nothing).

set -uo pipefail

if [ "$#" -ne 1 ] || [ ! -f "$1/bundle.toml" ]; then
  echo "usage: $0 <bundle directory>" >&2
  exit 2
fi
bundle="$(cd "$1" && pwd)"
repo_root="$(cd "$bundle/../.." && pwd)"

inconclusive() {
  echo "verify: INCONCLUSIVE: $*" >&2
  exit 2
}

# The bundle's patches, in order, from its manifest.
mapfile -t patches < <(python3 -I -c '
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    data = tomllib.load(f)
for p in data["pr"]["patches"]:
    print(p)
' "$bundle/bundle.toml") || inconclusive "cannot read $bundle/bundle.toml"
[ "${#patches[@]}" -gt 0 ] || inconclusive "the manifest names no patch"

work="$(mktemp -d -t type2-runtime-verify-XXXXXX)"
trap 'rm -rf "$work"' EXIT

# The test the series adds, from the patch files themselves (only tests/).
mkdir "$work/tests-tree"
for patch in "${patches[@]}"; do
  (cd "$work/tests-tree" && git apply --include='tests/*' "$bundle/$patch") ||
    inconclusive "cannot take the tests out of $patch"
done
test_file="$(cd "$work/tests-tree" && find tests -type f | sort | head -n 1)"
[ -n "$test_file" ] || inconclusive "the series adds no test under tests/"
case "$test_file" in
*.py) test_cmd=(python3 -I "$work/tests-tree/$test_file" --rounds "${ROUNDS:-100}") ;;
*.sh) test_cmd=(bash "$work/tests-tree/$test_file") ;;
*) inconclusive "unknown kind of test: $test_file" ;;
esac

export PATH="/run/wrappers/bin:$PATH"
if [ -z "${MKSQUASHFS:-}" ]; then
  MKSQUASHFS="$(command -v mksquashfs || true)"
fi
[ -n "$MKSQUASHFS" ] || inconclusive "no mksquashfs on PATH and MKSQUASHFS unset"
export MKSQUASHFS

# build_runtime <out link> [patch...]: our derivation on the bundle's base
# commit (upstreamSource), with the given patches applied.
build_runtime() {
  local out="$1"
  shift
  local list="" p
  for p in "$@"; do
    list+=" $p"
  done
  nix build --impure --out-link "$out" --expr "
    let
      flake = builtins.getFlake \"$repo_root\";
      pkgs = import flake.inputs.nixpkgs { system = builtins.currentSystem; };
      rt = import $repo_root/nix/appimage-runtime.nix { inherit pkgs; inherit (pkgs) lib; };
      arch = if pkgs.stdenv.hostPlatform.isAarch64 then \"aarch64\" else \"x86_64\";
      base = rt.mkRuntime { inherit arch; source = rt.upstreamSource; };
    in
      if [ $list ] == [ ] then base
      else base.overrideAttrs (old: { patches = [ $list ]; pname = old.pname + \"-verify\"; })
  " || return 1
  find -L "$out/bin" -name 'runtime-*' -type f | head -n 1
}

base_sha="$(python3 -I -c '
import sys, tomllib
with open(sys.argv[1], "rb") as f:
    print(tomllib.load(f)["upstream"]["base_sha"])
' "$bundle/bundle.toml")"
python3 -I -c '
import re, sys
src = open(sys.argv[1]).read()
m = re.search(r"upstreamSource = \{.*?rev = \"([0-9a-f]{40})\"", src, re.S)
sys.exit(0 if m and m.group(1) == sys.argv[2] else 1)
' "$repo_root/nix/appimage-runtime.nix" "$base_sha" ||
  inconclusive "nix/appimage-runtime.nix upstreamSource is not the bundle's base_sha $base_sha; pass PATCHED_RUNTIME and UNPATCHED_RUNTIME"

if [ -z "${UNPATCHED_RUNTIME:-}" ]; then
  UNPATCHED_RUNTIME="$(build_runtime "$work/unpatched")" || inconclusive "the unpatched build failed"
fi
if [ -z "${PATCHED_RUNTIME:-}" ]; then
  patch_paths=()
  for patch in "${patches[@]}"; do
    patch_paths+=("$bundle/$patch")
  done
  PATCHED_RUNTIME="$(build_runtime "$work/patched" "${patch_paths[@]}")" || inconclusive "the patched build failed"
fi

declare -A status
run_test() {
  local label="$1" runtime="$2"
  [ -x "$runtime" ] || inconclusive "$label runtime $runtime is not executable"
  echo "== $label: $runtime (sha256 $(sha256sum "$runtime" | cut -d' ' -f1))"
  "${test_cmd[@]}" "$runtime" 2>&1 | sed 's/^/   /'
  status[$label]="${PIPESTATUS[0]}"
  echo "   exit status ${status[$label]}"
}

echo "bundle: $(basename "$bundle"), base $base_sha, test $test_file"
run_test unpatched "$UNPATCHED_RUNTIME"
run_test patched "$PATCHED_RUNTIME"
if [ -n "${RELEASE_RUNTIME:-}" ]; then
  run_test release "$RELEASE_RUNTIME"
fi

for label in "${!status[@]}"; do
  [ "${status[$label]}" = 2 ] && inconclusive "the test could not run against the $label runtime"
done
[ "${status[unpatched]}" = 1 ] || inconclusive "the unpatched runtime passes the test: it does not reproduce the bug"
if [ -n "${RELEASE_RUNTIME:-}" ] && [ "${status[release]}" != 1 ]; then
  inconclusive "the release runtime passes the test"
fi
if [ "${status[patched]}" != 0 ]; then
  echo "verify: REPRODUCED: the patched runtime fails its own test" >&2
  exit 1
fi
echo "verify: FIXED: the patched runtime passes; the unpatched one${RELEASE_RUNTIME:+ and the release} fail"
exit 0
