#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: the dev shell provides a working Xcode toolchain AND keeps every
# Rust/C build on the Nix-pinned Apple SDK.
#
# These two pull in opposite directions through a single variable. DEVELOPER_DIR
# selects the sysroot for every compile: the Nix cc-wrapper's
# nix-support/darwin-sdk-setup.bash derives
# SDKROOT="$DEVELOPER_DIR/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"
# on each `cc` invocation, so pointing DEVELOPER_DIR at /Applications/Xcode.app
# silently moves the whole workspace off the pinned SDK. But the pinned SDK
# (`apple-sdk_15`) ships no toolchain, so pointing DEVELOPER_DIR at it leaves
# `xcodebuild` — and therefore Appium's Mac2 driver, which drives macOS through
# the WebDriverAgentMac XCTest bundle — unusable.
#
# The resolution is that the ambient DEVELOPER_DIR/SDKROOT stay on the Nix SDK
# and Xcode tooling gets the real toolchain per-invocation: dev-bin/xcodebuild
# for the command line and the `bin/appium` launcher for Appium's own process.
#
# This test pins BOTH halves, because either one alone is easy to restore by
# breaking the other:
#
#   1. a full Xcode is resolvable and is a genuine Xcode bundle;
#   2. plain `xcodebuild -version` works with no caller-supplied environment;
#   3. the shim hands its child the Xcode DEVELOPER_DIR and NO SDKROOT;
#   4. the ambient DEVELOPER_DIR/SDKROOT are still the Nix SDK;
#   5. `xcrun --sdk macosx` still resolves inside /nix/store (SC23 B4);
#   6. a real link still embeds the Nix SDK version, measured from the Mach-O;
#   7. xcodebuild's own macosx SDK is NOT the Nix SDK, so an Xcode-versioned
#      compiler is never paired with a mismatched SDK;
#   8. `appium driver doctor mac2` reports zero required fixes.
#
# Run inside the Nix dev shell (just computer-use-macos-xcode-toolchain).

set -euo pipefail

pass=0
fail=0
skip=0

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"

log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
mkdir -p "$log_dir"
# Deliberately not cleaned up: the FAIL messages point at files in here, so they
# have to outlive the run, like the other computer-use smoke tests' logs.
work_dir="$(mktemp -d "$log_dir/xcode-toolchain-XXXXXX")"

ok() {
  echo "  PASS  $1${2:+  ($2)}"
  pass=$((pass + 1))
}

ko() {
  echo "  FAIL  $1${2:+  ($2)}"
  fail=$((fail + 1))
}

skipped() {
  echo "  SKIP  $1${2:+  ($2)}"
  skip=$((skip + 1))
}

results() {
  echo ""
  echo "--- Results: $pass passed, $fail failed, $skip skipped ---"
  if ((fail > 0)); then
    exit 1
  fi
  exit 0
}

echo "=== macOS Xcode toolchain / Nix SDK coexistence smoke test ==="
echo ""

if [[ "$(uname -s)" != "Darwin" ]]; then
  for check in \
    "a full Xcode developer dir is resolvable" \
    "the resolved developer dir is a genuine Xcode bundle" \
    "xcodebuild on PATH is the dev-bin shim" \
    "xcodebuild -version works with no caller-supplied environment" \
    "the shim gives its child the Xcode DEVELOPER_DIR and no SDKROOT" \
    "the shim strips the Nix toolchain variables xcodebuild reads as build settings" \
    "the ambient toolchain variables still select the Nix cc-wrapper" \
    "the ambient DEVELOPER_DIR is still the Nix SDK" \
    "the ambient SDKROOT is still the Nix SDK" \
    "xcrun --sdk macosx still resolves inside the Nix store" \
    "a real link embeds the Nix-pinned SDK version" \
    "xcodebuild does not build against the Nix SDK" \
    "appium driver doctor mac2 reports no required fixes"; do
    skipped "$check" "not macOS"
  done
  results
fi

# --- 1. A full Xcode is resolvable -----------------------------------------

# shellcheck source=../../scripts/lib/system-xcode.sh
. "$repo_root/scripts/lib/system-xcode.sh"

xcode_dir="$(ah_xcode_developer_dir || true)"
if [[ -n "$xcode_dir" && "$xcode_dir" != /nix/store/* && -x "$xcode_dir/usr/bin/xcodebuild" ]]; then
  ok "a full Xcode developer dir is resolvable" "$xcode_dir"
else
  ko "a full Xcode developer dir is resolvable" "resolved '${xcode_dir:-<none>}'"
  # Everything below depends on this, and reporting eleven identical failures
  # hides which one is the real problem.
  results
fi

# The same identity check appium-xcode's getPath() applies, so a developer dir
# that merely happens to contain an xcodebuild-shaped file cannot pass.
bundle_id="$(
  /usr/bin/defaults read "$(dirname "$xcode_dir")/Info" CFBundleIdentifier 2>/dev/null || true
)"
if [[ "$bundle_id" == "com.apple.dt.Xcode" ]]; then
  ok "the resolved developer dir is a genuine Xcode bundle" "$bundle_id"
else
  ko "the resolved developer dir is a genuine Xcode bundle" "CFBundleIdentifier='${bundle_id:-<none>}'"
fi

# --- 2. `xcodebuild` works with nothing supplied by the caller --------------

resolved_xcodebuild="$(command -v xcodebuild || true)"
if [[ "$resolved_xcodebuild" == "$repo_root/dev-bin/xcodebuild" ]]; then
  ok "xcodebuild on PATH is the dev-bin shim" "$resolved_xcodebuild"
else
  ko "xcodebuild on PATH is the dev-bin shim" "resolved '${resolved_xcodebuild:-<none>}'"
fi

# No env override: this is exactly what a recipe or Appium gets.
if xcodebuild -version >"$work_dir/xcodebuild-version.log" 2>&1; then
  xcode_version="$(sed -n 's/^Xcode \([0-9][0-9.]*\)$/\1/p' "$work_dir/xcodebuild-version.log" | head -1)"
  xcode_major="${xcode_version%%.*}"
  # 13 is the floor appium-mac2-driver's own doctor enforces.
  if [[ -n "$xcode_major" ]] && ((xcode_major >= 13)); then
    ok "xcodebuild -version works with no caller-supplied environment" "Xcode $xcode_version"
  else
    ko "xcodebuild -version works with no caller-supplied environment" \
      "unparseable or too old: $(tr '\n' ' ' <"$work_dir/xcodebuild-version.log")"
  fi
else
  ko "xcodebuild -version works with no caller-supplied environment" \
    "$(tr '\n' ' ' <"$work_dir/xcodebuild-version.log")"
fi

# --- 3. The shim's contract, observed from the child process ---------------

# A stub toolchain reports the environment it was actually handed, which is the
# only way to see that SDKROOT is removed rather than merely overridden later.
stub="$work_dir/stub-xcode/Contents/Developer"
mkdir -p "$stub/usr/bin"
# The toolchain variables below are reported with the same <unset> convention,
# because `xcodebuild` treats an environment variable whose name matches a build
# setting as a command-line-level setting override -- so what matters is whether
# the variable reaches the child at all, not what it would have been set to.
toolchain_vars=(CC CXX LD AR AS RANLIB NM STRIP SIZE STRINGS OBJCOPY OBJDUMP
  NIX_CFLAGS_COMPILE NIX_CFLAGS_COMPILE_FOR_TARGET NIX_LDFLAGS NIX_LDFLAGS_FOR_TARGET)

{
  echo "#!/usr/bin/env bash"
  echo 'echo "DEVELOPER_DIR=${DEVELOPER_DIR-<unset>}"'
  echo 'echo "SDKROOT=${SDKROOT-<unset>}"'
  for var in "${toolchain_vars[@]}"; do
    echo "echo \"$var=\${$var-<unset>}\""
  done
  echo 'echo "ARGV=$*"'
} >"$stub/usr/bin/xcodebuild"
chmod +x "$stub/usr/bin/xcodebuild"

if AH_XCODE_DEVELOPER_DIR="$stub" xcodebuild -probe-arg >"$work_dir/stub.log" 2>&1 &&
  grep -qx "DEVELOPER_DIR=$stub" "$work_dir/stub.log" &&
  grep -qx "SDKROOT=<unset>" "$work_dir/stub.log" &&
  grep -qx "ARGV=-probe-arg" "$work_dir/stub.log"; then
  ok "the shim gives its child the Xcode DEVELOPER_DIR and no SDKROOT"
else
  ko "the shim gives its child the Xcode DEVELOPER_DIR and no SDKROOT" "log=$work_dir/stub.log"
fi

# --- 3b. The shim strips the Nix stdenv's toolchain variables ---------------
#
# This is load-bearing for Appium Mac2, not cosmetic. `xcodebuild` promotes any
# environment variable whose name is a build setting into a command-line-level
# override, and the Nix stdenv exports CC/CXX/LD/AR/... -- all of which are also
# Xcode build settings. Their values are bare command names (`CC=clang`), so
# Xcode resolves them through the dev shell's PATH and compiles with the Nix
# cc-wrapper instead of its own clang; the wrapper then injects
# NIX_CFLAGS_COMPILE (`-isystem <libcxx+apple-sdk-26>`) on top of the Xcode SDK
# and the two header sets collide.
#
# Measured against appium-mac2-driver's WebDriverAgentMac project: with these
# variables inherited the build fails with exit code 65 and
#
#   Conflicting types for 'unctrl'
#   Could not build module 'Darwin'
#   Could not build module 'CoreFoundation'
#   note: Candidate '<Xcode>/usr/lib/libclang.dylib' skipped because it did not
#         match the configured compiler
#
# With them removed the same command reports `** TEST BUILD SUCCEEDED **`, which
# is what makes a Mac2 session possible at all.
leaked=""
for var in "${toolchain_vars[@]}"; do
  if ! grep -qx "$var=<unset>" "$work_dir/stub.log"; then
    leaked+=" $var"
  fi
done
if [[ -z "$leaked" ]]; then
  ok "the shim strips the Nix toolchain variables xcodebuild reads as build settings" \
    "${#toolchain_vars[@]} variables"
else
  ko "the shim strips the Nix toolchain variables xcodebuild reads as build settings" \
    "leaked:$leaked; log=$work_dir/stub.log"
fi

# The stripping must be scoped to the shim's child. If the dev shell itself lost
# these, every cargo build would stop using the Nix cc-wrapper -- the exact
# breakage the shim exists to avoid causing.
if [[ "${CC:-}" == "clang" && "${CXX:-}" == "clang++" && -n "${NIX_CFLAGS_COMPILE+x}" ]]; then
  ok "the ambient toolchain variables still select the Nix cc-wrapper" "CC=$CC"
else
  ko "the ambient toolchain variables still select the Nix cc-wrapper" \
    "CC='${CC:-<unset>}' CXX='${CXX:-<unset>}' NIX_CFLAGS_COMPILE=${NIX_CFLAGS_COMPILE+<set>}"
fi

# --- 4. The Nix SDK pin is untouched ---------------------------------------

if [[ "${DEVELOPER_DIR:-}" == /nix/store/*apple-sdk* ]]; then
  ok "the ambient DEVELOPER_DIR is still the Nix SDK" "$DEVELOPER_DIR"
else
  ko "the ambient DEVELOPER_DIR is still the Nix SDK" "DEVELOPER_DIR='${DEVELOPER_DIR:-<unset>}'"
fi

nix_sdk_version=""
if [[ "${SDKROOT:-}" == /nix/store/*/MacOSX*.sdk ]]; then
  sdk_leaf="$(basename "$SDKROOT")"
  sdk_leaf="${sdk_leaf#MacOSX}"
  nix_sdk_version="${sdk_leaf%.sdk}"
fi
if [[ -n "$nix_sdk_version" && -d "${SDKROOT:-/nonexistent}" ]]; then
  ok "the ambient SDKROOT is still the Nix SDK" "MacOSX$nix_sdk_version.sdk"
else
  ko "the ambient SDKROOT is still the Nix SDK" "SDKROOT='${SDKROOT:-<unset>}'"
fi

# SC23 B4: cc-rs falls back to `xcrun --sdk macosx` whenever SDKROOT is absent or
# rejected, so this has to keep resolving inside the store, without the "unable
# to find sdk: 'macosx'" error the export exists to prevent.
if xcrun --sdk macosx --show-sdk-path >"$work_dir/xcrun-sdk-path.log" 2>&1; then
  xcrun_sdk="$(tail -1 "$work_dir/xcrun-sdk-path.log")"
else
  xcrun_sdk=""
fi
if [[ "$xcrun_sdk" == /nix/store/* ]] && ! grep -q "unable to find sdk" "$work_dir/xcrun-sdk-path.log"; then
  ok "xcrun --sdk macosx still resolves inside the Nix store" "$xcrun_sdk"
else
  ko "xcrun --sdk macosx still resolves inside the Nix store" \
    "$(tr '\n' ' ' <"$work_dir/xcrun-sdk-path.log")"
fi

# --- 5. What a real link actually embeds -----------------------------------

# The decisive measurement: not what an environment variable says, but the SDK
# version the linker stamps into the Mach-O — the same LC_BUILD_VERSION field
# cc-rs and rustc reproducibility depends on.
if [[ -n "$nix_sdk_version" ]]; then
  printf 'int main(void) { return 0; }\n' >"$work_dir/probe.c"
  if cc "$work_dir/probe.c" -o "$work_dir/probe" 2>"$work_dir/cc.log"; then
    linked_sdk="$(
      /usr/bin/otool -l "$work_dir/probe" |
        awk '/LC_BUILD_VERSION/ {found = 1} found && $1 == "sdk" {print $2; exit}'
    )"
    # 15.5 and 15.5.0 are the same SDK; compare without the trailing zero.
    if [[ "${linked_sdk%.0}" == "${nix_sdk_version%.0}" ]] &&
      ! grep -q "unable to find sdk" "$work_dir/cc.log"; then
      ok "a real link embeds the Nix-pinned SDK version" "LC_BUILD_VERSION sdk $linked_sdk"
    else
      ko "a real link embeds the Nix-pinned SDK version" \
        "embedded '${linked_sdk:-<none>}', expected '$nix_sdk_version'; cc log=$work_dir/cc.log"
    fi
  else
    ko "a real link embeds the Nix-pinned SDK version" "cc failed; log=$work_dir/cc.log"
  fi
else
  ko "a real link embeds the Nix-pinned SDK version" "no Nix SDK version to compare against"
fi

# --- 6. Xcode is never paired with the Nix SDK -----------------------------

# Swift refuses an Xcode-versioned compiler against a foreign SDK ("no such
# module 'SwiftShims'"), and the repo's Xcode projects are Swift.
if xcodebuild -sdk macosx -version Path >"$work_dir/xcodebuild-sdk.log" 2>&1; then
  xcodebuild_sdk="$(tail -1 "$work_dir/xcodebuild-sdk.log")"
else
  xcodebuild_sdk=""
fi
if [[ -n "$xcodebuild_sdk" && "$xcodebuild_sdk" != /nix/store/* && -d "$xcodebuild_sdk" ]]; then
  ok "xcodebuild does not build against the Nix SDK" "$(basename "$xcodebuild_sdk")"
else
  ko "xcodebuild does not build against the Nix SDK" \
    "$(tr '\n' ' ' <"$work_dir/xcodebuild-sdk.log")"
fi

# --- 7. Appium's own view of the toolchain ---------------------------------

# appium-xcode's getPath() reads process.env.DEVELOPER_DIR directly and never
# falls back to xcode-select once it is set, so this passes only if the `appium`
# launcher itself corrects the variable — a PATH shim cannot reach it.
if command -v appium >/dev/null 2>&1; then
  if appium driver doctor mac2 >"$work_dir/doctor.log" 2>&1 &&
    grep -q "0 required fixes needed" "$work_dir/doctor.log"; then
    ok "appium driver doctor mac2 reports no required fixes" \
      "$(sed -n 's/.*Diagnostic completed, \(.*\) ###.*/\1/p' "$work_dir/doctor.log" | head -1)"
  else
    ko "appium driver doctor mac2 reports no required fixes" "log=$work_dir/doctor.log"
  fi
else
  ko "appium driver doctor mac2 reports no required fixes" "appium not on PATH; run inside the dev shell"
fi

results
