#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build the unsigned macOS Electron .app bundle (Apple Silicon / arm64 only) and
# its prerequisites, then locate the produced bundle. Signing/notarization are
# handled by later CI steps. Run via `just build-macos-electron-app <version>`
# so it executes in the reproducible Nix dev shell.
#
# macOS is arm64-only: ort/ONNX Runtime (pulled by the `embeddings` feature via
# fastembed) has no x86_64-apple-darwin prebuilt, so a universal build cannot
# link its Intel slice.
#
# Honors the electron-builder env set by the CI step (CSC_IDENTITY_AUTO_DISCOVERY,
# SKIP_CODESIGN, PROVISION_PROFILE_*).
set -euo pipefail

VERSION="${1:?usage: build-macos-electron-app.sh <version>}"

# Build prerequisites (already inside the Nix dev shell via the Justfile shell).
# ah-lib's compiled workflows and their staged Node.js packages come from the
# recipe's `stage-ah-lib-runtime` dependency, which runs before this script;
# beforePack.cjs refuses to package without them.
just electron-build-webui
just build-cli-darwin-arm64
just build-ai-agents-darwin
just build-sandbox-tools-darwin
# Stage the portable ONNX Runtime dylib closure into nix-out/onnxruntime/lib so
# electron-builder can embed it at Contents/Resources/cli/lib. Without this, `ah`'s
# @rpath/libonnxruntime.<ver>.dylib is unresolved and afterPack.cjs's bundle guard
# fails the build (0.5.0 M2).
just build-onnxruntime-portable-darwin
just build-agentharborfs-extension-release

# Build the renderer/main bundle, then package the unsigned .app in a single
# directory scope. The version is stamped into the packaged app's package.json
# through electron-builder's extraMetadata, not into electron-app/package.json:
# no build edits a tracked file to stamp it (specs/Packaging.md § "Version and
# revision stamp"). electron-builder names the output directory and
# CFBundleShortVersionString after it. beforePack.cjs adds the revision.
(
  cd electron-app
  yarn build:dev
  # Every preload and renderer the main process loads (electron-app/bundle-files.json);
  # electron-builder packs dist-electron/ as it finds it, so check it first.
  python3 -I ../scripts/check-electron-app-payload.py --dist-electron dist-electron
  yarn electron-builder --mac --arm64 --dir -c.extraMetadata.version="$VERSION"
)

# Locate the produced .app for the runner's architecture.
ARCH="$(uname -m)"
case "$ARCH" in
arm64) ARCH_NAME="arm64" ;;
x86_64) ARCH_NAME="x64" ;;
*)
  echo "Unsupported architecture: $ARCH" >&2
  exit 1
  ;;
esac
APP="electron-app/release/${VERSION}/mac-${ARCH_NAME}/Agent Harbor.app"
if [[ ! -d "$APP" ]]; then
  echo "::error::Expected app bundle not found at $APP" >&2
  /usr/bin/find electron-app/release -maxdepth 3 -name 'Agent Harbor.app' -print || true
  exit 1
fi
echo "Built: $APP"
