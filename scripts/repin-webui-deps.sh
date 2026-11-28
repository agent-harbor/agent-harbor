#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Repin the WebUI dependency fingerprint and the fixed-output Yarn cache
# together (nix/webui-csr.nix), after any change to a workspace manifest,
# yarn.lock, .yarnrc.yml or the locked platform input. `just repin-webui-deps`.
#
#   1. `yarn install --mode=update-lockfile`, so a manifest edit that never
#      reached yarn.lock (bd442f4bee's `@electron/fuses`) is resolved first;
#      the cache's `yarn install --immutable` would refuse it otherwise.
#   2. Pin the evaluated fingerprint.
#   3. Build `.#webui-csr-deps` with lib.fakeHash and pin the hash Nix reports.
#      The old hash is never trusted: a fixed-output path is addressed by its
#      hash, so building under a stale one can substitute a stale cache.
#   4. Copy both pins into tests/webui_csr_deps_contract.py, whose copies are
#      hard-coded on purpose (see the comment there).
#   5. Build `.#webui-csr`, which installs offline from the new cache and
#      bundles, proving the pinned cache is complete.
#
# Run it in the dev shell (yarn, nix). Commit every file it changes together.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "$root"

nix_file=nix/webui-csr.nix
oracle=tests/webui_csr_deps_contract.py
fake_hash="sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="

# The platform submodule is a Yarn workspace member. Without its checkout
# Yarn silently drops `@agent-harbor/platform@workspace:platform` from the
# lockfile, and the flake (which reads the locked platform input) disagrees.
platform_status="$(git submodule status platform)"
case "$platform_status" in
" "*) ;;
*)
  echo "repin-webui-deps: the platform submodule is not checked out at its committed revision:" >&2
  echo "  $platform_status" >&2
  echo "Run \`git submodule update --init platform\` first." >&2
  exit 1
  ;;
esac

pin() { nix eval --raw ".#webuiDependencyPins.$1"; }

# Replace exactly one occurrence of $2 by $3 in file $1.
replace_once() {
  local file="$1" old="$2" new="$3" count
  count="$(grep -cF -- "$old" "$file" || true)"
  if [[ "$count" != 1 ]]; then
    echo "repin-webui-deps: expected exactly one '$old' in $file, found $count" >&2
    exit 1
  fi
  OLD="$old" NEW="$new" perl -pi -e 's/\Q$ENV{OLD}\E/$ENV{NEW}/' "$file"
}

echo "==> yarn install --mode=update-lockfile"
YARN_ENABLE_TELEMETRY=0 yarn install --mode=update-lockfile

# Until both pins are final, any failure or interrupt puts nix/webui-csr.nix
# back as it was, so a rerun starts from a consistent file. The refreshed
# yarn.lock is kept: it is correct either way.
log="$(mktemp)"
backup="$(mktemp)"
cp "$nix_file" "$backup"
pinned=
cleanup() {
  if [[ -z "$pinned" ]]; then
    cp "$backup" "$nix_file"
    echo "repin-webui-deps: did not finish; $nix_file restored" >&2
  fi
  rm -f "$log" "$backup"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

old_fingerprint="$(pin expectedFingerprint)"
old_hash="$(pin cacheHash)"
new_fingerprint="$(pin fingerprint)"
echo "==> fingerprint: $old_fingerprint -> $new_fingerprint"
if [[ "$new_fingerprint" != "$old_fingerprint" ]]; then
  replace_once "$nix_file" "\"$old_fingerprint\"" "\"$new_fingerprint\""
fi

echo "==> fixed-output cache: building .#webui-csr-deps with lib.fakeHash"
replace_once "$nix_file" "outputHash = \"$old_hash\";" "outputHash = \"$fake_hash\";"
if nix build --no-link -L .#webui-csr-deps >"$log" 2>&1; then
  echo "repin-webui-deps: .#webui-csr-deps built under lib.fakeHash; refusing to guess the hash" >&2
  exit 1
fi
new_hash="$(sed -n 's/^ *got: *\(sha256-[A-Za-z0-9+/=]*\)$/\1/p' "$log" | tail -n 1)"
if [[ -z "$new_hash" ]]; then
  tail -n 40 "$log" >&2
  echo "repin-webui-deps: the cache build failed for a reason other than its hash (above)" >&2
  exit 1
fi
replace_once "$nix_file" "outputHash = \"$fake_hash\";" "outputHash = \"$new_hash\";"
echo "==> cache hash: $old_hash -> $new_hash"

# By name, not by old value: the oracle may already disagree with the Nix
# file (a hand repin of one side, 4179bbe584), and that is what this fixes.
FP="$new_fingerprint" HASH="$new_hash" perl -0pi -e '
  (s/^EXPECTED_FINGERPRINT = "[^"]*"$/EXPECTED_FINGERPRINT = "$ENV{FP}"/m) == 1 or die "EXPECTED_FINGERPRINT not found once\n";
  (s/^EXPECTED_CACHE_HASH = "[^"]*"$/EXPECTED_CACHE_HASH = "$ENV{HASH}"/m) == 1 or die "EXPECTED_CACHE_HASH not found once\n";
' "$oracle"
pinned=1

echo "==> verifying: offline .#webui-csr build from the new cache"
nix build --no-link -L .#webui-csr
python3 "$oracle"
python3 scripts/hooks/check-webui-deps-pin.py
python3 scripts/hooks/check-webui-deps-fingerprint.py

echo "Repinned. Commit together: $nix_file $oracle yarn.lock"
echo "If the fingerprint moved but the cache hash did not, say why in the comment above"
echo "expectedDependencyManifestFingerprint (the dependency set is unchanged)."
