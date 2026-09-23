#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bundle Agent Harbor Nix packages into distributable Linux formats.
#
# M18: Package Naming
# -------------------
# This script produces Nix bundler packages with the `-nix` suffix to distinguish
# them from the lightweight nfpm packages. For example:
#   - agent-harbor-nix_1.0.0_amd64.deb   (this script, Nix bundler)
#   - agent-harbor_1.0.0_amd64.deb       (nfpm lightweight)
#
# Supported formats:
#   deb       - Debian/Ubuntu .deb package  (via NixOS/bundlers#toDEB)
#   rpm       - Fedora/RHEL .rpm package    (via NixOS/bundlers#toRPM)
#   appimage  - Portable AppImage           (via ralismark/nix-appimage)
#
# Usage:
#   ./scripts/bundle-linux-package.sh <format> [package] [output-link]
#
# Arguments:
#   format      Package format: deb, rpm, or appimage
#   package     Nix package to bundle (default: agent-harbor)
#               Supported packages:
#                 - agent-harbor      Complete suite (meta package)
#                 - agent-harbor-fs   FUSE filesystem host only
#                 - agent-harbor-cli  CLI tools only (ah, daemon)
#   output-link Output symlink name (default: result-<format>[-<package>]-nix)
#
# Examples:
#   # Bundle the complete agent-harbor package (produces agent-harbor-nix_*.deb)
#   ./scripts/bundle-linux-package.sh deb
#
#   # Bundle individual split packages
#   ./scripts/bundle-linux-package.sh deb agent-harbor-fs
#   ./scripts/bundle-linux-package.sh deb agent-harbor-cli
#   ./scripts/bundle-linux-package.sh rpm agent-harbor-fs
#
#   # Bundle all split packages at once
#   ./scripts/bundle-linux-package.sh deb all
#
# M13: Linux Package Split
# -------------------------
# As part of M13, the agent-harbor package is split into modular components:
#   - agent-harbor-fs:  AgentHarborFS filesystem components, depends on fuse3
#   - agent-harbor-cli: ah, ah-fs-snapshots-daemon, depends on agent-harbor-fs
#   - agent-harbor:     Meta package depending on agent-harbor-cli
#
# Note: Bundler functions are re-exported in the local flake (nix/packages.nix)
# so that `nix bundle --bundler .#<name>` uses the versions pinned in flake.lock.
# These bundlers only produce Linux artifacts; the script exits with an error
# on non-Linux hosts.
#
# Package Dependencies
# --------------------
# The Nix packages define runtime dependencies via passthru.runtimeDependencies
# (e.g., agent-harbor-fs depends on fuse3). However, the NixOS/bundlers create
# self-contained packages that bundle all dependencies from the Nix store rather
# than declaring system package dependencies in the .deb/.rpm control files.
#
# This means:
#   - The generated packages are fully self-contained and portable
#   - No system fuse3 package is required (libfuse3 is bundled)
#   - The passthru.runtimeDependencies attribute is preserved for introspection
#     but not automatically translated to .deb Depends: or .rpm Requires:
#
# For users who prefer using system fuse3, they can install it alongside:
#   apt install fuse3  # For .deb systems
#   dnf install fuse3  # For .rpm systems
#
# The bundled package will work regardless of system fuse3 presence.
#
# Lightweight Package Alternative (M17)
# --------------------------------------
# For smaller packages (~15-20MB vs ~77MB), use the lightweight nfpm packages:
#   just bundle-deb                 # Lightweight (default)
#   just bundle-deb-nix            # This script (Nix bundler, self-contained)
#
# Lightweight packages use the system dynamic linker and declare proper
# system package dependencies (fuse3). Use Nix bundler packages for:
#   - Air-gapped environments
#   - Systems without fuse3 available
#   - Complete isolation from system libraries

set -euo pipefail

FORMAT="${1:?Usage: $0 <deb|rpm|appimage> [package] [output-link]}"
PACKAGE="${2:-agent-harbor}"
OUTPUT_LINK="${3:-}"

# Validate package name
VALID_PACKAGES="agent-harbor agent-harbor-fs agent-harbor-cli all"
if [[ ! " ${VALID_PACKAGES} " =~ " ${PACKAGE} " ]]; then
  echo "Error: unknown package '${PACKAGE}'." >&2
  echo "Valid packages: ${VALID_PACKAGES}" >&2
  exit 1
fi

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "Error: .${FORMAT} bundling is only supported on Linux." >&2
  exit 1
fi

# Additional binaries that should be symlinked in /usr/bin
# The NixOS bundler only creates a symlink for mainProgram (ah)
# We need to add symlinks for these important binaries
ADDITIONAL_CLI_BINARIES="ah-fs-snapshots-daemon codex codex-acp claude-code-acp"

# Post-process deb package to add additional /usr/bin symlinks
# The NixOS bundler only symlinks the mainProgram, but we need all CLI tools accessible
add_deb_symlinks() {
  local deb_file="$1"
  local binaries="$2"
  local temp_dir

  temp_dir=$(mktemp -d -p "${RUNNER_TEMP:-${TMPDIR:-/tmp}}" deb_symlinks.XXXXXX 2>/dev/null || mktemp -d)
  trap "rm -rf '${temp_dir}'" EXIT

  echo "  Adding symlinks for: ${binaries}"

  # Extract the deb package
  if ! dpkg-deb -R "${deb_file}" "${temp_dir}/pkg"; then
    echo "  Warning: dpkg-deb -R failed on ${deb_file}, skipping symlink addition"
    rm -rf "${temp_dir}"
    trap - EXIT
    return 1
  fi

  # Find the main binary symlink to get the store path
  # The bundler may create symlinks in /bin or /usr/bin depending on version
  local ah_link=""
  local bin_dir=""

  if [[ -L "${temp_dir}/pkg/bin/ah" ]]; then
    ah_link=$(readlink "${temp_dir}/pkg/bin/ah")
    bin_dir="${temp_dir}/pkg/bin"
  elif [[ -L "${temp_dir}/pkg/usr/bin/ah" ]]; then
    ah_link=$(readlink "${temp_dir}/pkg/usr/bin/ah")
    bin_dir="${temp_dir}/pkg/usr/bin"
  fi

  if [[ -z "${ah_link}" ]]; then
    echo "  Warning: Could not find ah symlink in /bin or /usr/bin, skipping"
    rm -rf "${temp_dir}"
    trap - EXIT
    return 0
  fi

  # Extract the store path (e.g., /nix/store/xxx-agent-harbor-cli)
  local store_path
  store_path=$(echo "${ah_link}" | sed 's|/bin/ah$||')

  echo "  Store path: ${store_path}"
  echo "  Bin dir: ${bin_dir}"

  # Add symlinks for additional binaries
  for bin in ${binaries}; do
    local target="${store_path}/bin/${bin}"
    # Check if the binary exists in the extracted package (in the nix store)
    if [[ -e "${temp_dir}/pkg${target}" ]] || [[ -L "${temp_dir}/pkg${target}" ]]; then
      ln -sf "${target}" "${bin_dir}/${bin}"
      echo "    Added: ${bin} -> ${target}"
    else
      echo "    Warning: ${target} not found in package, skipping"
    fi
  done

  # Repack the deb
  if ! dpkg-deb -b "${temp_dir}/pkg" "${deb_file}.new"; then
    echo "  Warning: dpkg-deb -b failed to repack ${deb_file}, skipping"
    rm -rf "${temp_dir}"
    trap - EXIT
    return 1
  fi
  mv "${deb_file}.new" "${deb_file}"

  trap - EXIT
  rm -rf "${temp_dir}"
}

# Post-process rpm package to add additional /usr/bin symlinks
add_rpm_symlinks() {
  local rpm_file="$1"
  local binaries="$2"

  # RPM post-processing is more complex, would need rpm2cpio + cpio + rpmbuild
  # For now, print a note
  echo "  Note: RPM symlink addition not yet implemented"
  echo "  Binaries available via: /nix/store/<hash>-agent-harbor-cli/bin/<binary>"
}

# Helper function to bundle a single package
# M18: Output links now include -nix suffix to distinguish from lightweight packages
bundle_package() {
  local format="$1"
  local pkg="$2"
  local output="${3:-result-${format}-${pkg}-nix}"

  echo "Building Nix bundler .${format} package for ${pkg}..."
  echo "Note: This is a self-contained package (~77MB). For lightweight packages, use just bundle-${format}"

  case "${format}" in
  deb)
    nix bundle --bundler .#toDEB ".#${pkg}" -o "${output}"
    ;;
  rpm)
    nix bundle --bundler .#toRPM ".#${pkg}" -o "${output}"
    ;;
  appimage)
    nix bundle --bundler .#toAppImageNS ".#${pkg}" -o "${output}"
    ;;
  esac

  # Post-process to add additional symlinks for CLI packages
  if [[ "${pkg}" == "agent-harbor-cli" ]] || [[ "${pkg}" == "agent-harbor" ]]; then
    local pkg_file
    pkg_file=$(find "$(realpath "${output}")" -maxdepth 1 -name "*.${format}" -print -quit 2>/dev/null || true)
    if [[ -z "${pkg_file}" ]]; then
      pkg_file=$(find "$(realpath "${output}")" -name "*.${format}" -print -quit 2>/dev/null || true)
    fi

    if [[ -n "${pkg_file}" ]] && [[ -f "${pkg_file}" ]]; then
      # Copy to writable location for modification
      local pkg_copy="${output}.pkg.${format}"
      cp "${pkg_file}" "${pkg_copy}"

      case "${format}" in
      deb)
        if command -v dpkg-deb >/dev/null 2>&1; then
          if add_deb_symlinks "${pkg_copy}" "${ADDITIONAL_CLI_BINARIES}"; then
            # Replace the original symlink with the modified package
            rm -f "${output}"
            mkdir -p "${output}"
            mv "${pkg_copy}" "${output}/$(basename "${pkg_file}")"
          else
            echo "  Warning: add_deb_symlinks failed, keeping original package"
            rm -f "${pkg_copy}"
          fi
        else
          echo "  Note: dpkg-deb not available, skipping symlink addition"
          rm -f "${pkg_copy}"
        fi
        ;;
      rpm)
        add_rpm_symlinks "${pkg_copy}" "${ADDITIONAL_CLI_BINARIES}"
        rm -f "${pkg_copy}"
        ;;
      esac
    fi
  fi

  echo "Done. Package created at: ${output}"
}

# Handle "all" to bundle all split packages
if [[ "${PACKAGE}" == "all" ]]; then
  echo "Building all Nix bundler split packages in ${FORMAT} format..."
  echo ""

  for pkg in agent-harbor-fs agent-harbor-cli agent-harbor; do
    bundle_package "${FORMAT}" "${pkg}"
    echo ""
  done

  echo "All Nix bundler packages built successfully."
  exit 0
fi

# Set default output link if not provided (M18: includes -nix suffix)
if [[ -z "${OUTPUT_LINK}" ]]; then
  if [[ "${PACKAGE}" == "agent-harbor" ]]; then
    OUTPUT_LINK="result-${FORMAT}-nix"
  else
    OUTPUT_LINK="result-${FORMAT}-${PACKAGE}-nix"
  fi
fi

case "${FORMAT}" in
deb)
  bundle_package deb "${PACKAGE}" "${OUTPUT_LINK}"
  ;;
rpm)
  bundle_package rpm "${PACKAGE}" "${OUTPUT_LINK}"
  ;;
appimage)
  bundle_package appimage "${PACKAGE}" "${OUTPUT_LINK}"
  ;;
*)
  echo "Error: unknown format '${FORMAT}'. Supported: deb, rpm, appimage" >&2
  exit 1
  ;;
esac
