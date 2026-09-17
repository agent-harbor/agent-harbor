#!@shell@
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Launcher for the Nix-pinned Appium runtime.
#
# Appium finds its drivers through the extension manifest stored under
# APPIUM_HOME, and it requires that directory to be writable: every subcommand
# except `server --no-perms-check` calls `requireDir(appiumHome, true)` in
# appium/build/lib/config.js, and in practice a read-only APPIUM_HOME fails even
# earlier, when Appium writes `package.hash` beside the manifest (observed as
# EACCES).  Same root cause either way.  The pinned manifest that registers the
# vendored Mac2 driver is generated during the Nix build, so it lives in a
# read-only store path and cannot be APPIUM_HOME itself.
#
# This launcher therefore projects that manifest into a per-user directory
# keyed by the Appium store path.  The directory holds nothing but a copy of
# the pinned manifest: every driver is still loaded from the absolute
# /nix/store install path recorded inside it, a rebuilt Appium gets a fresh
# directory instead of inheriting stale registrations, and no driver is ever
# fetched from the network.  APPIUM_HOME is set rather than defaulted, because
# an inherited APPIUM_HOME would silently replace the pinned driver set with
# whatever `appium driver install` last wrote into a user's home directory.

set -euo pipefail

# Absolute paths rather than a PATH prefix: Appium and everything it spawns
# inherit this environment, and the launcher has no business reordering their
# PATH just to reach five coreutils binaries.
coreutils="@coreutils@/bin"

appium_root="@appiumRoot@"
store_manifest="$appium_root/lib/appium/node_modules/.cache/appium/extensions.yaml"

cache_base="${XDG_CACHE_HOME:-${HOME:-${TMPDIR:-/tmp}}/.cache}"
APPIUM_HOME="$cache_base/agent-harbor/appium-home/${appium_root##*/}"
manifest_dir="$APPIUM_HOME/node_modules/.cache/appium"

# Refresh unconditionally and atomically: the copy is under a kilobyte, which
# is cheaper than reasoning about when a partially written or hand-edited
# projection should be repaired, and the rename keeps concurrent Appium
# launches from ever observing a truncated manifest.
"$coreutils/mkdir" -p "$manifest_dir"
staged="$("$coreutils/mktemp" "$manifest_dir/.extensions.yaml.XXXXXX")"
"$coreutils/cat" "$store_manifest" >"$staged"
"$coreutils/chmod" 0644 "$staged"
"$coreutils/mv" -f "$staged" "$manifest_dir/extensions.yaml"

export APPIUM_HOME

# macOS: hand Appium a DEVELOPER_DIR that holds a real toolchain.
#
# The Mac2 driver drives macOS through the WebDriverAgentMac XCTest bundle,
# which it builds and runs with `xcodebuild`.  The Nix dev shell exports
# DEVELOPER_DIR=<nix apple-sdk_15> because that variable also selects the
# sysroot for every cargo build (see scripts/lib/system-xcode.sh), and that
# derivation is SDK-only: no xcodebuild, no XCTest.  A PATH shim is not enough
# here — appium-xcode's getPath() reads process.env.DEVELOPER_DIR directly and,
# when it is set, never consults xcode-select, so `appium driver doctor mac2`
# fails its Xcode check in-process before any tool is spawned.
#
# So fix it up for the Appium process (and everything it spawns) only.  SDKROOT
# is unset with it: a leaked Nix SDK would pair an Xcode-versioned compiler with
# a differently versioned SDK.  When no Xcode is installed the environment is
# left exactly as inherited, so non-macOS hosts and Xcode-less machines behave
# as before.  AH_XCODE_DEVELOPER_DIR is the dev shell's cached answer; the
# fallback keeps this working when Appium is run straight out of the store.
# (`$coreutils/uname` rather than /usr/bin/uname: NixOS has no /usr/bin, and
# this launcher runs on Linux too.)
if [ "$("$coreutils/uname" -s)" = "Darwin" ]; then
  developer_dir="${AH_XCODE_DEVELOPER_DIR:-}"
  if [ -z "$developer_dir" ] || [ ! -x "$developer_dir/usr/bin/xcodebuild" ]; then
    developer_dir=""
    # `xcode-select -p` echoes $DEVELOPER_DIR, so ask it with the Nix value out
    # of the way, and refuse a /nix/store answer outright.
    selected="$(/usr/bin/env -u DEVELOPER_DIR -u SDKROOT /usr/bin/xcode-select -p 2>/dev/null || true)"
    case "$selected" in
    /nix/store/*) selected="" ;;
    esac
    for candidate in "$selected" /Applications/Xcode.app/Contents/Developer \
      /Applications/Xcode*.app/Contents/Developer; do
      if [ -n "$candidate" ] && [ -x "$candidate/usr/bin/xcodebuild" ]; then
        developer_dir="$candidate"
        break
      fi
    done
  fi
  if [ -n "$developer_dir" ]; then
    export DEVELOPER_DIR="$developer_dir"
    unset SDKROOT
  fi

  # macOS: give the Mac2 driver the BSD `ps`, not the Nix one.
  #
  # appium-mac2-driver tracks its WebDriverAgentMac host process with
  # `exec('ps', ['axu', '-o', 'ppid'])` (build/lib/wda-mac.js) — BSD syntax,
  # resolved by bare name through PATH. The dev shell puts nixpkgs' procps
  # ahead of /bin, and that build refuses the entitlement-gated columns:
  #
  #   ps: %mem: requires entitlement       (and vsz, rss, time)
  #
  # which is a hard exit 1, so creating a Mac2 session dies with
  # `Command 'ps axu -o ppid' exited with code 1` *after* WebDriverAgentMac has
  # already come up. `ps` is the only external tool the driver resolves this
  # way, so shim exactly that one name rather than prefixing PATH with /bin and
  # silently re-resolving everything else Appium spawns — notably `xcodebuild`,
  # which must keep resolving to the repo's dev-bin shim.
  #
  # The shim lives *beside* APPIUM_HOME, not inside it: the pin smoke test
  # asserts that APPIUM_HOME gains nothing but the projected manifest, because
  # a run-time driver download is exactly what would show up in there. Keeping
  # that directory pristine keeps the assertion meaningful.
  if [ -x /bin/ps ]; then
    shim_dir="$cache_base/agent-harbor/appium-bin/${appium_root##*/}"
    "$coreutils/mkdir" -p "$shim_dir"
    "$coreutils/ln" -sf /bin/ps "$shim_dir/ps"
    PATH="$shim_dir:${PATH:-}"
    export PATH
  fi
fi

exec "$appium_root/lib/appium/node_modules/appium/index.js" "$@"
