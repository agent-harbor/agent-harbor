#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC27 — build & import both AH base-image families locally so the
# SC15 harness's `run.sh --base-family={nixos,ubuntu}` selector can
# pick either one without further setup.
#
# Build steps:
#   - Family A (NixOS): `nix build .#nixosConfigurations.ah-linux-nixos-base-<arch>.config.system.build.toplevel`
#     wrapped via `nixos-generators --format incus` into a tarball,
#     then `incus image import ... --alias ah-linux-nixos-base`.
#   - Family B (Ubuntu): `make ubuntu-image-<arch>` under
#     packaging/sc27-base-images/ubuntu/, then `docker save | incus
#     image import - --alias ah-linux-ubuntu-base`.
#
# Usage:
#   tests/sc15-incus/scripts/build-base-images.sh \
#     [--family={nixos|ubuntu|both}] \
#     [--arch={aarch64|x86_64|host}] \
#     [--apt-repo-url=<url-or-local>]
#
# Defaults: --family=both --arch=host. When `--apt-repo-url=local`
# is passed the Ubuntu build picks up the local APT repo served from
# /srv/local-apt (caller must populate it ahead of time).

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
FAMILY="both"
ARCH="host"
APT_REPO_URL=""

log() { printf '[sc27:build] %s\n' "$*" >&2; }
fail() {
  printf '[sc27:build:FAIL] %s\n' "$*" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
  --family=*) FAMILY="${1#--family=}" ;;
  --family)
    FAMILY="$2"
    shift
    ;;
  --arch=*) ARCH="${1#--arch=}" ;;
  --arch)
    ARCH="$2"
    shift
    ;;
  --apt-repo-url=*) APT_REPO_URL="${1#--apt-repo-url=}" ;;
  --apt-repo-url)
    APT_REPO_URL="$2"
    shift
    ;;
  --help | -h)
    sed -n '1,30p' "$0"
    exit 0
    ;;
  *) fail "unknown arg: $1" ;;
  esac
  shift
done

# Resolve host arch when requested.
if [ "$ARCH" = "host" ]; then
  case "$(uname -m)" in
  aarch64 | arm64) ARCH="aarch64" ;;
  x86_64) ARCH="x86_64" ;;
  *) fail "unsupported host arch: $(uname -m)" ;;
  esac
fi
log "target arch: $ARCH"
log "target family: $FAMILY"

build_nixos() {
  log "Family A: building NixOS base image for $ARCH..."
  local sys
  case "$ARCH" in
  aarch64) sys="aarch64-linux" ;;
  x86_64) sys="x86_64-linux" ;;
  *) fail "unsupported arch for NixOS family: $ARCH" ;;
  esac

  # Prefer nixos-generators (produces an 'incus' format tarball
  # directly). Fall back to the toplevel system path + manual tar if
  # the helper is unavailable.
  if command -v nixos-generate >/dev/null 2>&1; then
    log "using nixos-generators --format incus"
    nixos-generate \
      --format incus \
      --flake "$REPO_ROOT#ah-linux-nixos-base-${sys}" \
      -o "$REPO_ROOT/result-ah-linux-nixos-base-${ARCH}"
  else
    log "nixos-generators not on PATH — falling back to plain toplevel + tar; see packaging/sc27-base-images/nixos/README.md for the proper incus-format build"
    nix build --print-out-paths --accept-flake-config \
      "$REPO_ROOT#nixosConfigurations.ah-linux-nixos-base-${sys}.config.system.build.toplevel" \
      >"$REPO_ROOT/result-ah-linux-nixos-base-${ARCH}.toplevel"
  fi

  if command -v incus >/dev/null 2>&1; then
    log "importing into Incus as alias ah-linux-nixos-base..."
    if incus image show ah-linux-nixos-base >/dev/null 2>&1; then
      incus image delete ah-linux-nixos-base || true
    fi
    if [ -f "$REPO_ROOT/result-ah-linux-nixos-base-${ARCH}/nixos-image.tar.xz" ]; then
      incus image import \
        "$REPO_ROOT/result-ah-linux-nixos-base-${ARCH}/nixos-image.tar.xz" \
        --alias ah-linux-nixos-base
    elif [ -f "$REPO_ROOT/result-ah-linux-nixos-base-${ARCH}" ]; then
      incus image import \
        "$REPO_ROOT/result-ah-linux-nixos-base-${ARCH}" \
        --alias ah-linux-nixos-base
    else
      log "no incus-format artifact found; the toplevel-only fallback cannot be incus-imported directly"
    fi
  else
    log "incus not present — skipping import (this is fine on a developer Mac that drives SC15 via SSH into a Linux VM)"
  fi
}

build_ubuntu() {
  log "Family B: building Ubuntu base image for $ARCH..."
  local mk_target
  case "$ARCH" in
  aarch64) mk_target="ubuntu-image-aarch64" ;;
  x86_64) mk_target="ubuntu-image-x86_64" ;;
  *) fail "unsupported arch for Ubuntu family: $ARCH" ;;
  esac

  local makedir="$REPO_ROOT/packaging/sc27-base-images/ubuntu"
  local make_args=()
  if [ -n "$APT_REPO_URL" ]; then
    case "$APT_REPO_URL" in
    local | file://*)
      local apt_url="${APT_REPO_URL/local/file:///srv/local-apt}"
      make_args+=("APT_REPO_URL=$apt_url" "SKIP_GPG_CHECK=true")
      log "using local APT repo: $apt_url"
      ;;
    *)
      make_args+=("APT_REPO_URL=$APT_REPO_URL")
      ;;
    esac
  fi

  if ! command -v docker >/dev/null 2>&1; then
    log "docker not on PATH — cannot build Ubuntu image. Install docker (or moby-buildx) and rerun. See packaging/sc27-base-images/ubuntu/README.md."
    return 1
  fi
  (cd "$makedir" && make "$mk_target" "${make_args[@]}")

  if command -v incus >/dev/null 2>&1; then
    log "exporting docker image and importing into Incus as alias ah-linux-ubuntu-base..."
    local tag_arch
    case "$ARCH" in
    aarch64) tag_arch="arm64" ;;
    x86_64) tag_arch="amd64" ;;
    esac
    if incus image show ah-linux-ubuntu-base >/dev/null 2>&1; then
      incus image delete ah-linux-ubuntu-base || true
    fi
    docker save "ah-linux-ubuntu-base:dev-${tag_arch}" |
      incus image import - --alias ah-linux-ubuntu-base
  else
    log "incus not present — skipping import"
  fi
}

case "$FAMILY" in
nixos) build_nixos ;;
ubuntu) build_ubuntu ;;
both)
  build_nixos
  build_ubuntu
  ;;
*) fail "unsupported --family: $FAMILY" ;;
esac

log "done. Use ./tests/sc15-incus/run.sh --base-family={nixos,ubuntu} <scenario>"
