#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build the Agent Harbor macOS speech-synthesis-provider tap (M3.b1) with the
# Command Line Tools clang alone.
#
# The whole point of this script is what it does *not* need. There is no
# .xcodeproj, no xcodebuild, no Xcode: an app extension is a bundle with an
# Info.plist, a Mach-O whose entry point is _NSExtensionMain, and a code
# signature. All three are reachable from clang(1) and codesign(1), both of
# which ship in the Command Line Tools. That matters because the managed
# executor image (nix/vm-recipes/macos-executor) carries CLT only -- which is
# already what confines Appium Mac2 to the current-user path there.
#
# Layout produced:
#
#   <out>/AgentHarborSpeechProvider.app
#     Contents/Info.plist                     <- Host-Info.plist
#     Contents/MacOS/ah-speech-provider       <- the container + diagnostic
#     Contents/PlugIns/AHSpeechTap.appex
#       Contents/Info.plist                   <- Extension-Info.plist
#       Contents/MacOS/AHSpeechTap            <- the provider
#
# Usage:
#   build-speech-provider.sh [--out <dir>] [--sign <identity>]
#
# `--sign` defaults to ad-hoc ("-"). A real identity is only needed if the
# bundle has to satisfy a designated requirement; registration itself does not
# care, and the managed image's own signing identity is applied by the caller
# when it does.

set -euo pipefail

src_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
out_dir="${TMPDIR:-/tmp}/ah-speech-provider"
sign_identity="-"

die() {
  echo "build-speech-provider: $*" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --out)
    out_dir="${2:?}"
    shift 2
    ;;
  --sign)
    sign_identity="${2:?}"
    shift 2
    ;;
  -h | --help)
    sed -n '4,30p' "${BASH_SOURCE[0]}"
    exit 0
    ;;
  *) die "unknown argument: $1" ;;
  esac
done

[[ "$(uname -s)" == "Darwin" ]] || die "the speech provider is macOS only"

app="$out_dir/AgentHarborSpeechProvider.app"
appex="$app/Contents/PlugIns/AHSpeechTap.appex"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$appex/Contents/MacOS"

cp "$src_dir/Host-Info.plist" "$app/Contents/Info.plist"
cp "$src_dir/Extension-Info.plist" "$appex/Contents/Info.plist"

# The container. Nothing exotic: a plain Foundation executable.
clang -Wall -Werror -fobjc-arc -mmacosx-version-min=13.0 \
  -o "$app/Contents/MacOS/ah-speech-provider" \
  "$src_dir/ah_speech_provider_host.m" \
  -framework Foundation -framework AVFAudio

# The extension. Two things make this an appex rather than a program:
#
#   -e _NSExtensionMain   the entry point Foundation exports for extensions;
#                         there is no main() in ah_speech_provider.m.
#   -bundle_loader-less   it is a normal Mach-O executable (not a -bundle):
#                         Apple's own appex binaries carry LC_MAIN, and
#                         pluginkit refuses a bundle whose executable is not
#                         executable.
#
# `-Wl,-fatal_warnings` is deliberately not used: the linker warns about the
# non-standard entry point on some SDKs, and that warning is the intended
# state.
#
# ah_speech_tap_files.c holds the capture's file rules (private directory,
# 0600 log, no symbolic links followed) in plain C, so that they are also
# built and tested on Linux by tests/computer-use/speech_tap_files_test.py.
clang -Wall -Werror -fobjc-arc -mmacosx-version-min=13.0 \
  -o "$appex/Contents/MacOS/AHSpeechTap" \
  "$src_dir/ah_speech_provider.m" "$src_dir/ah_speech_tap_files.c" \
  -framework Foundation -framework AVFAudio -framework AudioToolbox \
  -e _NSExtensionMain

# Sign inside-out: the extension first, then the container that embeds it.
#
# The extension's entitlements are load-bearing, not cosmetic: pkd refuses to
# register a plug-in that is not sandboxed ("plug-ins must be sandboxed"), and
# the sandbox then has to be reopened for the one path the tap writes. See
# Extension.entitlements for the measurement behind both halves.
codesign --force --sign "$sign_identity" --timestamp=none \
  --entitlements "$src_dir/Extension.entitlements" "$appex"
codesign --force --sign "$sign_identity" --timestamp=none "$app"

echo "$app"
