#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Cross-compile the `ah` CLI to aarch64-unknown-linux-gnu.
#
# SC24 background: this script was originally created as a workaround
# for the missing flake-built NixOS image so the SC15 incus harness
# could boot a Nix-aarch64 NixOS instance that already contained a
# working `ah` binary without doing an in-VM build. SC26 verified the
# script works but documented an unsolved cross-store interpreter
# mismatch: the binary's interpreter is a /nix/store/<hash>-glibc path
# from the dev shell's nixpkgs revision, which does not resolve inside
# an Incus container booted from `images:nixos/unstable` (different
# nixpkgs hash).
#
# SC27 supersedes this workaround for the SC15 use case: Family A of
# the SC27 base-image plan builds the NixOS image from this repo's
# flake, so `pkgs.ah` resolves against the image's own store at
# install time and there is no cross-store interpreter mismatch.
#
# This script is retained for ad-hoc developer use (e.g. quickly
# producing an aarch64-linux `ah` binary on a Mac for opportunistic
# testing in an existing aarch64 Linux environment). It is NO LONGER
# part of the SC15 critical path; see
# packaging/sc27-base-images/nixos/README.md and
# tests/sc15-incus/scripts/build-base-images.sh.
#
# Usage:
#   scripts/cross-compile/aarch64-linux.sh [--release|--debug] [-- <extra cargo args>]
#
# Output:
#   target/aarch64-unknown-linux-gnu/<profile>/ah
#
# Implementation notes
# --------------------
# Cargo's native cross-compile needs three things:
#   1. The Rust std for the target  — supplied by rust-overlay
#      (see nix/package-sets/rust-toolchain.nix; the
#      aarch64-unknown-linux-gnu target is in the toolchain when the
#      host is darwin or linux).
#   2. A linker that emits aarch64-linux ELF — we use
#      `pkgsCross.aarch64-multiplatform.stdenv.cc` from nixpkgs.  It
#      ships as `aarch64-unknown-linux-gnu-cc` after the cc wrapper.
#   3. Cargo target config — we wire CARGO_TARGET_*_LINKER and CC_/AR_
#      env vars rather than .cargo/config.toml so the same source tree
#      builds natively from x86_64-linux without the cross deps.

set -euo pipefail

PROFILE="release"
EXTRA_ARGS=()

while [[ $# -gt 0 ]]; do
  case "$1" in
  --release)
    PROFILE="release"
    shift
    ;;
  --debug)
    PROFILE="dev"
    shift
    ;;
  --)
    shift
    EXTRA_ARGS=("$@")
    break
    ;;
  *)
    echo "unknown arg: $1" >&2
    exit 2
    ;;
  esac
done

if ! command -v nix >/dev/null 2>&1; then
  echo "error: nix is required to materialise the cross C toolchain" >&2
  exit 1
fi

# Materialise the cross-compiler + a few system libs that
# `*-sys` crates pull in (openssl, libsystemd via pkg-config).
# We do this outside the `nix develop` shell so the dev shell
# stays slim on macOS where most devs never cross-compile.
materialise() {
  nix build --no-link --print-out-paths --accept-flake-config "$1" 2>&1 | tail -n 1
}

CROSS_CC_PREFIX="$(materialise 'nixpkgs#pkgsCross.aarch64-multiplatform.stdenv.cc')"
CROSS_OPENSSL_PREFIX="$(materialise 'nixpkgs#pkgsCross.aarch64-multiplatform.openssl.dev')"
CROSS_OPENSSL_LIB="$(materialise 'nixpkgs#pkgsCross.aarch64-multiplatform.openssl.out')"
# alsa-sys is pulled in transitively by cpal (ah-voice).  Even though
# the SC15 `ah` binary never exercises voice paths, the build link
# step needs the .so to resolve.  We materialise the cross alsa-lib
# and point pkg-config-aarch64-linux at it.
CROSS_ALSA_PREFIX="$(materialise 'nixpkgs#pkgsCross.aarch64-multiplatform.alsa-lib.dev')"
CROSS_ALSA_LIB="$(materialise 'nixpkgs#pkgsCross.aarch64-multiplatform.alsa-lib.out')"
# libseccomp — required by the in-process Linux sandbox in ah-cli.
CROSS_SECCOMP_LIB="$(materialise 'nixpkgs#pkgsCross.aarch64-multiplatform.libseccomp.lib')"
CROSS_SECCOMP_PREFIX="$(materialise 'nixpkgs#pkgsCross.aarch64-multiplatform.libseccomp.dev')"

if [[ -z "${CROSS_CC_PREFIX}" || ! -d "${CROSS_CC_PREFIX}/bin" ]]; then
  echo "error: failed to materialise pkgsCross.aarch64-multiplatform.stdenv.cc" >&2
  exit 1
fi

# The cc wrapper prefixes binaries with the target triple. Find the
# concrete tool names by scanning the bin dir — nixpkgs uses
# `aarch64-unknown-linux-gnu-{cc,ar,strip,...}`.
CROSS_CC="${CROSS_CC_PREFIX}/bin/aarch64-unknown-linux-gnu-cc"
CROSS_AR="${CROSS_CC_PREFIX}/bin/aarch64-unknown-linux-gnu-ar"
CROSS_LD="${CROSS_CC}"

for tool in "${CROSS_CC}" "${CROSS_AR}"; do
  if [[ ! -x "${tool}" ]]; then
    echo "error: expected ${tool} to be executable" >&2
    echo "       contents of ${CROSS_CC_PREFIX}/bin:" >&2
    ls -1 "${CROSS_CC_PREFIX}/bin" >&2 || true
    exit 1
  fi
done

export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="${CROSS_LD}"
export CC_aarch64_unknown_linux_gnu="${CROSS_CC}"
export AR_aarch64_unknown_linux_gnu="${CROSS_AR}"
# cc-rs honours CFLAGS_<target> for build scripts (e.g. ring).
export CFLAGS_aarch64_unknown_linux_gnu="-O2"

# openssl-sys honours these to skip its built-in detection logic.
# We point at the cross openssl derivation explicitly so the build
# script doesn't try to pkg-config-probe the host system.
export OPENSSL_DIR="${CROSS_OPENSSL_PREFIX}"
export OPENSSL_LIB_DIR="${CROSS_OPENSSL_LIB}/lib"
export OPENSSL_INCLUDE_DIR="${CROSS_OPENSSL_PREFIX}/include"
export OPENSSL_NO_VENDOR=1
export PKG_CONFIG_ALLOW_CROSS=1

# pkg-config: route alsa-sys / openssl-sys / etc. to the cross
# sysroot.  Subtle: the nixpkgs pkg-config-wrapper baked into the
# devshell PATH rewrites PKG_CONFIG_PATH to the *host* triple's
# variable (PKG_CONFIG_PATH_arm64_apple_darwin) and ignores
# PKG_CONFIG_PATH_<target> entirely — that wrapper exists to serve
# the host build, not the cross build.  We work around it by
# pointing PKG_CONFIG_<target> at an unwrapped pkg-config and feeding
# the cross sysroot paths via PKG_CONFIG_PATH_<target>.
UNWRAPPED_PKG_CONFIG="$(command -v pkg-config 2>/dev/null || true)"
if [[ -x "${UNWRAPPED_PKG_CONFIG}" ]]; then
  # Resolve the underlying tool that the wrapper exec's.  We grep
  # for the bare /nix/store/.../pkg-config-<version>/bin/pkg-config
  # invocation inside the wrapper script.  Fall back to the wrapper
  # itself if the heuristic fails (nixpkgs may have rearranged it).
  RAW_PKG_CONFIG="$(grep -oE '/nix/store/[a-z0-9]+-pkg-config-[0-9.]+/bin/pkg-config' "${UNWRAPPED_PKG_CONFIG}" 2>/dev/null | head -n 1 || true)"
  if [[ -n "${RAW_PKG_CONFIG}" && -x "${RAW_PKG_CONFIG}" ]]; then
    export PKG_CONFIG_aarch64_unknown_linux_gnu="${RAW_PKG_CONFIG}"
  fi
fi
CROSS_PC_PATH="${CROSS_ALSA_PREFIX}/lib/pkgconfig:${CROSS_OPENSSL_PREFIX}/lib/pkgconfig:${CROSS_SECCOMP_PREFIX}/lib/pkgconfig"
export PKG_CONFIG_PATH_aarch64_unknown_linux_gnu="${CROSS_PC_PATH}"
export PKG_CONFIG_LIBDIR_aarch64_unknown_linux_gnu="${CROSS_PC_PATH}"
export PKG_CONFIG_SYSROOT_DIR_aarch64_unknown_linux_gnu=""

# Pass -L flags to the cross linker so it can find the libs (the
# pkg-config wrapper would normally add these, but we're using the
# raw pkg-config to bypass the host wrapper above).
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="\
-C link-arg=-L${CROSS_ALSA_LIB}/lib \
-C link-arg=-L${CROSS_OPENSSL_LIB}/lib \
-C link-arg=-L${CROSS_SECCOMP_LIB}/lib"

PROFILE_FLAG=()
case "${PROFILE}" in
release) PROFILE_FLAG=("--release") ;;
dev) PROFILE_FLAG=() ;;
esac

echo "==> cross-compiling ah for aarch64-unknown-linux-gnu (${PROFILE})"
echo "    CC=${CROSS_CC}"
exec cargo build \
  --target aarch64-unknown-linux-gnu \
  -p ah-cli --bin ah \
  "${PROFILE_FLAG[@]}" \
  "${EXTRA_ARGS[@]}"
