# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared resolver for the *system* Apple developer directory.
#
# Source this file (`. scripts/lib/system-xcode.sh`) to get:
#
#   ah_system_developer_dir   print the machine's own developer dir; this may
#                             be /Library/Developer/CommandLineTools, which has
#                             swift/clang but NO xcodebuild.
#   ah_xcode_developer_dir    print a developer dir that really provides
#                             `xcodebuild` (i.e. a full Xcode.app), or fail.
#   ah_detect_system_xcode    export AH_XCODE_DEVELOPER_DIR from the above.
#
# WHY THIS EXISTS
# ---------------
# The dev shell deliberately exports DEVELOPER_DIR/SDKROOT pointing at the Nix
# `apple-sdk_15` derivation, because that is the only knob the Nix cc-wrapper
# reads: `nix-support/darwin-sdk-setup.bash` sets
# `SDKROOT="$DEVELOPER_DIR/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"`
# on every `cc`/`clang` invocation, so DEVELOPER_DIR — not SDKROOT — decides
# which sysroot every cargo build links against. Repointing it at Xcode would
# silently move the whole Rust workspace onto the Xcode SDK. See the SC23 B4
# comment in nix/devshell.nix.
#
# But `apple-sdk_15` is SDK-only: it ships headers, libs and frameworks and no
# toolchain, so with DEVELOPER_DIR aimed at it `xcodebuild` does not exist.
# Anything that drives Xcode — the `build-*-xcode` / FSKit recipes, and Appium's
# Mac2 driver, which builds and runs the WebDriverAgentMac XCTest bundle through
# `xcodebuild` — therefore needs the real Xcode, scoped to that invocation only.
#
# CRITICAL: `xcode-select -p` ECHOES $DEVELOPER_DIR when that variable is set,
# so a plain `xcode-select -p` inside the dev shell returns the NIX path. Query
# it with DEVELOPER_DIR and SDKROOT unset, and reject any /nix/store answer.
# (scripts/system-swift-build.sh documents the same trap; both now resolve the
# system toolchain through this one file so they cannot drift apart.)

# Print the machine's own developer directory, asked without the dev shell's
# Nix environment in the way. Falls back to the Command Line Tools location,
# which is what `xcode-select` itself defaults to. Fails on non-Darwin.
ah_system_developer_dir() {
  [ "$(uname -s)" = "Darwin" ] || return 1

  _ah_sysdev="$(env -u DEVELOPER_DIR -u SDKROOT /usr/bin/xcode-select -p 2>/dev/null || true)"
  case "$_ah_sysdev" in
  "" | /nix/store/*) _ah_sysdev="/Library/Developer/CommandLineTools" ;;
  esac

  [ -d "$_ah_sysdev" ] || {
    unset _ah_sysdev
    return 1
  }
  printf '%s\n' "$_ah_sysdev"
  unset _ah_sysdev
}

# Print a developer directory that actually provides `xcodebuild`. The Command
# Line Tools do not, so this is strictly "where is the full Xcode".
#
# Resolution order:
#   1. $AH_XCODE_DEVELOPER_DIR, if it really holds usr/bin/xcodebuild. An
#      explicit override that is wrong fails loudly rather than falling through
#      to a different Xcode than the caller asked for.
#   2. the machine's own `xcode-select` selection, if it holds xcodebuild.
#   3. an installed Xcode bundle under /Applications, plain Xcode.app first.
ah_xcode_developer_dir() {
  [ "$(uname -s)" = "Darwin" ] || return 1

  if [ -n "${AH_XCODE_DEVELOPER_DIR:-}" ]; then
    if [ -x "${AH_XCODE_DEVELOPER_DIR}/usr/bin/xcodebuild" ]; then
      printf '%s\n' "$AH_XCODE_DEVELOPER_DIR"
      return 0
    fi
    return 1
  fi

  _ah_xcdev="$(ah_system_developer_dir 2>/dev/null || true)"
  if [ -n "$_ah_xcdev" ] && [ -x "$_ah_xcdev/usr/bin/xcodebuild" ]; then
    printf '%s\n' "$_ah_xcdev"
    unset _ah_xcdev
    return 0
  fi

  for _ah_xcapp in /Applications/Xcode.app /Applications/Xcode*.app; do
    if [ -x "$_ah_xcapp/Contents/Developer/usr/bin/xcodebuild" ]; then
      printf '%s\n' "$_ah_xcapp/Contents/Developer"
      unset _ah_xcdev _ah_xcapp
      return 0
    fi
  done

  unset _ah_xcdev _ah_xcapp
  return 1
}

# Export AH_XCODE_DEVELOPER_DIR. The dev shell hook calls this once on entry so
# the answer is cached in the interactive environment and inherited by every
# `just` / script child, exactly like AH_TEST_FUSE_UNAVAILABLE. Returns non-zero
# (leaving the variable unset) when no full Xcode is installed, so the caller
# can report that once instead of failing every recipe.
ah_detect_system_xcode() {
  _ah_xcresolved="$(ah_xcode_developer_dir 2>/dev/null || true)"
  if [ -z "$_ah_xcresolved" ]; then
    unset _ah_xcresolved
    return 1
  fi
  AH_XCODE_DEVELOPER_DIR="$_ah_xcresolved"
  export AH_XCODE_DEVELOPER_DIR
  unset _ah_xcresolved
}
