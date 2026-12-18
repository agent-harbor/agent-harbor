#!/bin/bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# AHE-M1 preflight: does the executor's installed Xcode build Chromium 152 against the
# SDK Chromium names (26.5), the way Electron's build-tools set it up?
set -uo pipefail
P=$HOME/ahe-electron/preflight
mkdir -p $P
cd $P
TAG=152.0.7977.169
SDK_URL=https://dev-cdn-experimental.electronjs.org/xcode/MacOSX-26.5.sdk.zip
SDK_SHA=4d800d3de31f7042d18e3b740930222d5897414f0cfe328a9bb58dc29e4e4186
step() {
  echo
  echo "### $*"
}
step "1. build-tools ensureViableXCode: /usr/bin/xcodebuild -version must be > 14"
/usr/bin/xcodebuild -version
xcode-select -p
v=$(/usr/bin/xcodebuild -version | sed -n 's/^Xcode \([0-9]*\).*/\1/p')
[ "$v" -gt 14 ] && echo "PASS xcode major $v > 14" || echo "FAIL xcode major $v"
step "2. download SDK 26.5 as build-tools does, check its pinned sha256"
[ -f MacOSX.sdk.zip ] || curl -fsSL -o MacOSX.sdk.zip "$SDK_URL"
got=$(shasum -a 256 MacOSX.sdk.zip | cut -d' ' -f1)
echo "sha256 $got"
[ "$got" = "$SDK_SHA" ] && echo PASS-hash || echo FAIL-hash
rm -rf sdk && mkdir sdk && (cd sdk && unzip -q ../MacOSX.sdk.zip)
SDK=$(ls -d $P/sdk/*.sdk | head -1)
echo "SDK=$SDK"
/usr/libexec/PlistBuddy -c 'Print :ProductBuildVersion' "$SDK/System/Library/CoreServices/SystemVersion.plist" 2>/dev/null
python3 -c "import json,sys;d=json.load(open('$SDK/SDKSettings.json'));print('SDKSettings', d.get('Version'), d.get('MinimalDisplayName'))"
step "3. Chromium's own sdk_info.py and find_sdk.py at $TAG (use_system_xcode path)"
mkdir -p cr/build/config/apple cr/build/mac
for f in build/config/apple/sdk_info.py build/mac/find_sdk.py; do
  curl -fsSL "https://chromium.googlesource.com/chromium/src/+/refs/tags/$TAG/$f?format=TEXT" | base64 -d >cr/$f
  test -s cr/$f || {
    echo "FAIL empty $f"
    exit 1
  }
done
min=$(curl -fsSL "https://chromium.googlesource.com/chromium/src/+/refs/tags/$TAG/build/config/mac/mac_sdk.gni?format=TEXT" | base64 -d | sed -n 's/^ *mac_sdk_min = "\(.*\)"/\1/p')
echo "mac_sdk_min=$min"
mkdir -p out
python3 cr/build/config/apple/sdk_info.py --get_sdk_info --create_symlink_at sdk/xcode_links --root_build_dir out macosx && echo PASS-sdk_info
python3 cr/build/mac/find_sdk.py --print_sdk_path --print_bin_path --print_sdk_build "${min:-13.3}" && echo PASS-find_sdk
step "4. compile+link+run with Xcode 26.2 toolchain against SDK 26.5 (arm64, min 13.0)"
cat >hello.m <<'M'
#import <Foundation/Foundation.h>
#import <AppKit/AppKit.h>
int main(){ @autoreleasepool { NSLog(@"sdk-ok %@", NSProcessInfo.processInfo.operatingSystemVersionString); } return 0; }
M
xcrun clang -arch arm64 -isysroot "$SDK" -mmacosx-version-min=13.0 -fobjc-arc hello.m -framework Foundation -framework AppKit -o hello && ./hello && echo PASS-compile
otool -l hello | grep -A4 LC_BUILD_VERSION | grep -E "sdk|minos"
step "5. Xcode tools Chromium invokes from system Xcode"
for t in actool ibtool momc mapc; do xcrun --find $t >/dev/null 2>&1 && echo "$t: $(xcrun $t --version 2>/dev/null | head -c 120 | tr '\n' ' ')" || echo "$t: MISSING"; done
xcrun actool --version 2>&1 | head -5
echo
echo PREFLIGHT-DONE $(date)
