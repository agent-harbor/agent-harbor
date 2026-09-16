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
exec "$appium_root/lib/appium/node_modules/appium/index.js" "$@"
