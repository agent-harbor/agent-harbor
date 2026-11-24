#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# install-agents.sh -- bake the pinned agent CLIs into a session image.
#
# A Packer provisioner of the AWS session base image
# (infra/packer/aws-session-base.pkr.hcl). The session image carries the
# agent CLIs a session can run, each pinned by version and by the SHA-256 of
# its release archive for the image's architecture
# (specs/Cloud-VM-Base-Images.md §3.0, "Agent CLIs"). Today that is OpenCode.
#
# For each agent the script, failing closed at every step:
#   1. refuses a version that is not a release version (X.Y.Z), and a
#      missing or malformed SHA-256 for the machine's architecture, before
#      downloading anything;
#   2. downloads the release archive over HTTPS (redirects included) into a
#      private temporary directory;
#   3. checks the archive's SHA-256 against the pin BEFORE unpacking it;
#   4. unpacks it and requires exactly the expected executable;
#   5. runs `<agent> --version` from the staging directory, with a
#      throwaway HOME, and requires it to print the pinned version;
#   6. installs it as /usr/local/bin/<agent>, root:root 0755, through a
#      temporary file renamed into place, so a failure never leaves a partial
#      or unverified binary and never touches an installed one.
#
# /usr/local/bin is where the in-guest executor looks for an agent first
# (`resolve_agent_binary` in crates/ah-cli/src/server/in_vm_local_services.rs
# runs /usr/local/bin/<agent> when it exists), and it is on the PATH of the
# enrollment agent's unit (packaging/sc27-base-images/ubuntu/
# ah-server-enrollment-agent.service) and in Ubuntu's sudo secure_path, so
# the `agent` account the sudoers bridge drops to runs it either way.
#
# Environment (set by Packer from the template's pin variables):
#   AH_OPENCODE_VERSION          pinned OpenCode version, e.g. 1.18.31
#   AH_OPENCODE_SHA256_X86_64    SHA-256 of opencode-linux-x64-baseline.tar.gz
#   AH_OPENCODE_SHA256_AARCH64   SHA-256 of opencode-linux-arm64.tar.gz
#   AH_OPENCODE_RELEASE_URL      release download base (default: OpenCode's
#                                GitHub releases); the archive is
#                                <base>/v<version>/<asset>
# For tests only:
#   AH_AGENT_DESTDIR             install under this root instead of / (then
#                                the script need not run as root)
#   AH_AGENT_MACHINE             architecture to install for, instead of
#                                `uname -m`
#   AH_AGENT_TEST_ALLOW_FILE_URL set to 1 to also accept a file:// release
#                                URL (local test archives); without it
#                                only https:// is fetched
#
# The asset names and the x86_64 "-baseline" (AVX2-free) choice are the ones
# the repository's agent pins use (nix/agent-versions.nix, opencode-sources;
# scripts/agent_versions_common.py), so the image runs the same bytes the
# dev shell does.
#
# References:
#   - OpenCode releases: https://github.com/anomalyco/opencode/releases
#   - curl --proto:      https://curl.se/docs/manpage.html#--proto

set -euo pipefail

DESTDIR="${AH_AGENT_DESTDIR:-}"
MACHINE="${AH_AGENT_MACHINE:-$(uname -m)}"
BIN_DIR="${DESTDIR}/usr/local/bin"

die() {
  echo "install-agents.sh: $*" >&2
  exit 1
}

if [ -z "$DESTDIR" ] && [ "$(id -u)" -ne 0 ]; then
  die "must run as root (or with AH_AGENT_DESTDIR set, for tests)"
fi

# Normalise the architecture to Agent Harbor's vocabulary.
case "$MACHINE" in
x86_64 | amd64) ARCH=x86_64 ;;
aarch64 | arm64) ARCH=aarch64 ;;
*) die "unsupported architecture '$MACHINE' (x86_64 and aarch64 are pinned)" ;;
esac

# The release is fetched over HTTPS only. A test serves its stub archives
# from a file:// URL and says so explicitly; the image build never does.
DOWNLOAD_PROTOCOLS='=https'
if [ "${AH_AGENT_TEST_ALLOW_FILE_URL:-}" = 1 ]; then
  DOWNLOAD_PROTOCOLS='=https,file'
fi

WORK="$(mktemp -d)"
# The temporary name an install is staged under in the target directory,
# while one is in progress; removed on exit if the rename did not happen.
INSTALL_TMP=""
cleanup() {
  if [ -n "$INSTALL_TMP" ]; then
    rm -f -- "$INSTALL_TMP"
  fi
  rm -rf -- "${WORK:?}"
}
trap cleanup EXIT

# install_pinned_agent NAME VERSION SHA256 URL
#
# Installs the single executable NAME from the .tar.gz at URL as
# $BIN_DIR/NAME, after the checks described at the top of this file.
install_pinned_agent() {
  local name="$1" version="$2" sha256="$3" url="$4"
  local stage="$WORK/$name"
  local archive="$stage/release.tar.gz"

  echo "=== Agent CLI: $name $version ($ARCH) ==="

  if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    die "$name: '$version' is not a release version (X.Y.Z); an agent is pinned, never 'latest'"
  fi
  if [ -z "$sha256" ]; then
    die "$name $version: no SHA-256 is pinned for $ARCH; refusing to install an unverified binary"
  fi
  if ! [[ "$sha256" =~ ^[0-9a-f]{64}$ ]]; then
    die "$name $version: the pinned checksum '$sha256' is not a SHA-256 (64 lowercase hex digits)"
  fi

  mkdir -p "$stage/unpacked" "$stage/home"
  echo "Downloading $url"
  # Redirects (GitHub serves release assets from its object store) must
  # stay on HTTPS too.
  if ! curl --fail --silent --show-error --location \
    --proto "$DOWNLOAD_PROTOCOLS" --proto-redir '=https' \
    --retry 3 --connect-timeout 30 \
    --output "$archive" "$url"; then
    die "$name $version: downloading $url failed; nothing installed"
  fi

  local actual
  actual="$(sha256sum "$archive" | cut -d' ' -f1)"
  if [ "$actual" != "$sha256" ]; then
    die "$name $version: SHA-256 mismatch for $url: expected $sha256, got $actual; nothing installed"
  fi
  echo "SHA-256 verified: $actual"

  tar -xzf "$archive" -C "$stage/unpacked" --no-same-owner --no-same-permissions
  local entries
  entries="$(find "$stage/unpacked" -mindepth 1 -printf '%P\n' | sort)"
  if [ "$entries" != "$name" ] || [ -L "$stage/unpacked/$name" ] || [ ! -f "$stage/unpacked/$name" ]; then
    die "$name $version: the archive must hold exactly one regular file '$name', it holds: $(echo "$entries" | tr '\n' ' ')"
  fi
  chmod 0755 "$stage/unpacked/$name"

  # The version check runs the staged binary with a throwaway HOME and XDG
  # directories, so the image keeps no state of it in root's home.
  local reported
  if ! reported="$(cd "$stage/home" && env HOME="$stage/home" \
    XDG_CONFIG_HOME="$stage/home/.config" XDG_DATA_HOME="$stage/home/.local/share" \
    XDG_CACHE_HOME="$stage/home/.cache" XDG_STATE_HOME="$stage/home/.local/state" \
    "$stage/unpacked/$name" --version 2>&1)"; then
    die "$name $version: '$name --version' failed: $reported"
  fi
  reported="$(printf '%s' "$reported" | tr -d '\r' | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
  if [ "$reported" != "$version" ]; then
    die "$name: the pinned archive reports version '$reported', not $version; nothing installed"
  fi
  echo "$name --version: $reported"

  # Install through a temporary name in the target directory, then rename,
  # so the target is either the old binary or the verified new one.
  install -d -m 0755 "$BIN_DIR"
  local owner=()
  if [ "$(id -u)" -eq 0 ]; then
    owner=(-o root -g root)
  fi
  INSTALL_TMP="$BIN_DIR/.$name.ah-install.$$"
  install -m 0755 "${owner[@]}" "$stage/unpacked/$name" "$INSTALL_TMP"
  mv -f -- "$INSTALL_TMP" "$BIN_DIR/$name"
  INSTALL_TMP=""
  echo "Installed $BIN_DIR/$name ($version)"
}

# --- OpenCode -------------------------------------------------------------

OPENCODE_RELEASE_URL="${AH_OPENCODE_RELEASE_URL:-https://github.com/anomalyco/opencode/releases/download}"
case "$ARCH" in
x86_64)
  opencode_asset=opencode-linux-x64-baseline.tar.gz
  opencode_sha256="${AH_OPENCODE_SHA256_X86_64:-}"
  ;;
aarch64)
  opencode_asset=opencode-linux-arm64.tar.gz
  opencode_sha256="${AH_OPENCODE_SHA256_AARCH64:-}"
  ;;
esac
opencode_version="${AH_OPENCODE_VERSION:-}"
install_pinned_agent opencode "$opencode_version" "$opencode_sha256" \
  "$OPENCODE_RELEASE_URL/v$opencode_version/$opencode_asset"

echo "Agent CLIs installed."
