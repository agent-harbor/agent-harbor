# Xcode preflight on the darwin-arm64 build executor (2026-12-16)

<!-- cspell:words gclient xcassets actool ibtool mapc -->

Evidence for AHE-M1 of the [Agent Harbor Electron plan](../../2026-12-06-Agent-Harbor-Electron.milestones.org).
The question: does the executor's installed Xcode build Electron 44.12.1 (Chromium
152.0.7977.169), whose upstream builds use Xcode 26.6 (17F113) and the macOS 26.5
SDK, or must the operator install another Xcode first? `preflight.sh` is the script as
it ran. Nothing was built and nothing was installed outside its working directory.

## What decides it

- **Electron's build tools** (`electron/build-tools`, `src/utils/sdk.ts`, read at
  `ed66b88`, 2026-12-14): `ensureViableXCode` accepts any `/usr/bin/xcodebuild -version`
  newer than 14. `ensureSDK` then downloads the SDK version Chromium's
  `build/mac_toolchain.py` names, from Electron's CDN, checks a pinned SHA-256
  (`src/utils/sdks.json`), and `e build` passes it to GN as `mac_sdk_path`. The Xcode
  install supplies only the tools.
- **Chromium 152** (`build/config/mac/mac_sdk.gni`): an official build requires
  exactly SDK 26.5 build 25F70 (`mac_sdk_official_version`,
  `mac_sdk_official_build_version`), and with `use_system_xcode` it takes the tools from
  the installed Xcode. The only Xcode-version gate in `build/toolchain/apple/` is
  `xcode_version_int < 2600`, a behaviour switch; `mac_sdk_min` is 15.

## Result on the executor (Xcode 26.2, 17C52)

| Step                                                                                                        | Result                                                                                        |
| ----------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| build-tools' Xcode check                                                                                    | pass: Xcode 26 > 14                                                                           |
| SDK download, build-tools' URL                                                                              | pass: SHA-256 `4d800d3d…4186` as pinned; `SDKSettings.json` 26.5; `SystemVersion.plist` 25F70 |
| Chromium's `sdk_info.py` and `find_sdk.py` at the tag, `use_system_xcode` path                              | pass: Xcode 2620, toolchain and platform links created                                        |
| Compile, link and run an Objective-C program against SDK 26.5 with Xcode 26.2's clang (arm64, minimum 13.0) | pass: `LC_BUILD_VERSION` sdk 26.5, minos 13.0                                                 |
| `actool`, `ibtool`, `mapc` from the installed Xcode                                                         | present                                                                                       |

The first run of step 3 printed "pass" over empty scripts (the executor's `base64` is
GNU coreutils, which has no `-D`, and Python exits 0 on an empty file). It was rerun with
`-d` and a non-empty check; the table shows the rerun. `preflight.sh` carries the fix.

**Conclusion:** no Xcode install is needed for AHE-M1. The remaining proof is the
build's own `gn gen`, a few minutes after the sync.
