#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# AHE Linux proof build of unpatched Electron v44.12.1 (voice-mgr, 2026-12-07).
# Usage: phase.sh sync|build|zip. Runs inside the FHS env.
set -euo pipefail
ROOT="${AHE_ROOT:?}"
TAG=v44.12.1
JOBS=8
export PATH="$ROOT/depot_tools:$PATH"
export GIT_CACHE_PATH="$ROOT/git-cache"
export SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt
export DEPOT_TOOLS_METRICS=0
export GCLIENT_SUPPRESS_GIT_VERSION_WARNING=1
cd "$ROOT"
case "$1" in
sync)
  [ -d depot_tools ] || git clone --depth 1 https://chromium.googlesource.com/chromium/tools/depot_tools.git
  git config --global --get user.email >/dev/null || {
    echo "git user unset" >&2
    exit 2
  }
  cat >.gclient <<G
solutions = [{
  "name": "src/electron",
  "url": "https://github.com/electron/electron@refs/tags/$TAG",
  "deps_file": "DEPS",
  "managed": False,
  "custom_deps": {},
  "custom_vars": {},
}]
G
  gclient sync --no-history -D --jobs "$JOBS"
  # Electron's BUILD.gn reads .git/packed-refs and derives its version from the
  # tag; a --no-history checkout has neither.
  git -C src/electron tag -f "$TAG" HEAD
  git -C src/electron pack-refs --all
  touch src/electron/.git/packed-refs
  ;;
build)
  cd src
  # The FHS env's PKG_CONFIG_PATH points pkg-config at the host's (Nix store)
  # .pc files, which win over Chromium's sysroot (PKG_CONFIG_LIBDIR); the
  # sysroot alone must answer.
  unset PKG_CONFIG_PATH
  gn gen out/Release --args="import(\"//electron/build/args/release.gn\") use_remoteexec=false"
  ninja -C out/Release -j "$JOBS" electron
  ;;
zip)
  cd src
  ninja -C out/Release -j "$JOBS" electron:electron_dist_zip
  ls -la out/Release/dist.zip
  sha256sum out/Release/dist.zip
  ;;
esac
