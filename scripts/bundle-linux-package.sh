#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bundle the agent-harbor-fs Nix package into a self-contained .deb or .rpm.
#
# The release bundles only agent-harbor-fs with the Nix bundler (about 23 MB).
# Up to v0.6.17 it also bundled the whole agent-harbor package as a .deb, an
# .rpm and an AppImage (2.2 to 3.26 GB). All three were over GitHub's 2 GiB
# per-asset limit and no channel carried them, so the operator decided on
# 2026-11-18 to stop building them (specs/Packaging.md, "1. Nix Bundler
# Packages"; BPP-M2n). On Linux the full suite is the lightweight nfpm
# agent-harbor package (`just bundle-deb`, `just bundle-rpm`).
#
# M18: Package Naming
# -------------------
# The bundler names its output after the package and a placeholder version 1.0
# (agent-harbor-fs_1.0_amd64.deb). scripts/collect-linux-artifacts.sh renames it
# to carry `-nix` (agent-harbor-fs-nix_1.0_amd64.deb), so it never collides with
# the lightweight nfpm package (agent-harbor-fs_<version>-1_amd64.deb).
#
# Usage:
#   ./scripts/bundle-linux-package.sh <deb|rpm> agent-harbor-fs [output-link]
#
# Arguments:
#   format      deb (via NixOS/bundlers#toDEB) or rpm (via NixOS/bundlers#toRPM)
#   package     agent-harbor-fs (required; the only package the release bundles)
#   output-link Output symlink name (default: result-<format>-agent-harbor-fs-nix,
#               which scripts/collect-linux-artifacts.sh reads)
#
# Both arguments are checked before anything else runs, so a refused request
# never starts a Nix evaluation (tests/nix_bundler_release_outputs_test.py).
#
# Note: Bundler functions are re-exported in the local flake (flake.nix
# `flake.bundlers`) so that `nix bundle --bundler .#<name>` uses the versions
# pinned in flake.lock. These bundlers only produce Linux artifacts; the script
# exits with an error on non-Linux hosts.
#
# Links on PATH
# -------------
# The bundler links only the package's mainProgram (agentharborfs-fuse) into
# /bin. The script then repacks the package, the .deb with dpkg-deb and the .rpm
# with rpm2cpio, cpio and fpm, to link the package's other executable,
# agentharborfs-daemon, beside it, so the bundle puts on PATH what the
# lightweight nfpm agent-harbor-fs puts in /usr/bin
# (packaging/nfpm/agent-harbor-fs.yaml). The .deb and the .rpm get the same
# links (tests/bundle_linux_package_test.py). Without the repack tools the
# package keeps only the bundler's own link, with a note.
#
# Package Dependencies
# --------------------
# The Nix package declares fuse3 via passthru.runtimeDependencies. NixOS/bundlers
# creates a self-contained package that bundles every dependency from the Nix
# store instead of declaring system package dependencies, so no system fuse3
# package is required (libfuse3 is bundled), and the package works whether or
# not the system has one.

set -euo pipefail

readonly DECISION='(operator decision 2026-11-18, specs/Packaging.md "1. Nix Bundler Packages")'

FORMAT="${1:-}"
PACKAGE="${2:-}"
OUTPUT_LINK="${3:-}"

if [[ "${PACKAGE}" != "agent-harbor-fs" ]]; then
  echo "error: the release bundles only agent-harbor-fs with the Nix bundler ${DECISION}" >&2
  echo "usage: $0 <deb|rpm> agent-harbor-fs [output-link]" >&2
  exit 1
fi

case "${FORMAT}" in
deb) BUNDLER="toDEB" ;;
rpm) BUNDLER="toRPM" ;;
*)
  echo "error: unsupported format '${FORMAT}'. The release bundles agent-harbor-fs only as deb or rpm ${DECISION}" >&2
  exit 1
  ;;
esac

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "Error: .${FORMAT} bundling is only supported on Linux." >&2
  exit 1
fi

# The bundler links the package's mainProgram (nix/packages.nix,
# agent-harbor-fs meta.mainProgram); the rest of what the lightweight
# agent-harbor-fs puts in /usr/bin is linked beside it.
readonly MAIN_PROGRAM="agentharborfs-fuse"
readonly ADDITIONAL_BINARIES="agentharborfs-daemon"

# Link each of the binaries named in $2 next to the bundler's mainProgram link
# (MAIN_PROGRAM) in the unpacked package tree $1. The bundler links only the
# mainProgram, at /bin/<mainProgram> (nix-utils' buildFakeSingleDeb/RPM package
# `nix` and `bin`), or at /usr/bin/<mainProgram> in other versions; the store
# path that link points into is where the other binaries are. A binary the
# package does not carry gets a warning and no link. Returns 1 when the tree
# has no mainProgram link to anchor on.
link_extra_binaries() {
  local root="$1"
  local binaries="$2"
  local main_link=""
  local bin_dir=""

  if [[ -L "${root}/bin/${MAIN_PROGRAM}" ]]; then
    main_link=$(readlink "${root}/bin/${MAIN_PROGRAM}")
    bin_dir="${root}/bin"
  elif [[ -L "${root}/usr/bin/${MAIN_PROGRAM}" ]]; then
    main_link=$(readlink "${root}/usr/bin/${MAIN_PROGRAM}")
    bin_dir="${root}/usr/bin"
  fi

  if [[ -z "${main_link}" ]]; then
    echo "  Warning: Could not find ${MAIN_PROGRAM} symlink in /bin or /usr/bin, skipping"
    return 1
  fi

  # The store path (e.g., /nix/store/xxx-agent-harbor-fs)
  local store_path="${main_link%/bin/"${MAIN_PROGRAM}"}"

  echo "  Store path: ${store_path}"
  echo "  Bin dir: ${bin_dir}"

  local bin target
  for bin in ${binaries}; do
    target="${store_path}/bin/${bin}"
    # Check if the binary exists in the extracted package (in the nix store)
    if [[ -e "${root}${target}" ]] || [[ -L "${root}${target}" ]]; then
      ln -sf "${target}" "${bin_dir}/${bin}"
      echo "    Added: ${bin} -> ${target}"
    else
      echo "    Warning: ${target} not found in package, skipping"
    fi
  done
}

# A scratch directory for repacking a package, removed on exit. The bundled
# store paths are extracted read-only, so they are made writable first.
make_repack_dir() {
  local prefix="$1"
  mktemp -d -p "${RUNNER_TEMP:-${TMPDIR:-/tmp}}" "${prefix}.XXXXXX" 2>/dev/null || mktemp -d
}
remove_repack_dir() {
  chmod -R u+w "$1" 2>/dev/null || true
  rm -rf "$1"
}

# Post-process deb package to add additional /usr/bin symlinks
# The NixOS bundler only symlinks the mainProgram, but we need all CLI tools accessible
add_deb_symlinks() {
  local deb_file="$1"
  local binaries="$2"
  local temp_dir

  temp_dir=$(make_repack_dir deb_symlinks)
  trap "remove_repack_dir '${temp_dir}'" EXIT

  echo "  Adding symlinks for: ${binaries}"

  # Extract the deb package
  if ! dpkg-deb -R "${deb_file}" "${temp_dir}/pkg"; then
    echo "  Warning: dpkg-deb -R failed on ${deb_file}, skipping symlink addition"
    remove_repack_dir "${temp_dir}"
    trap - EXIT
    return 1
  fi

  if ! link_extra_binaries "${temp_dir}/pkg" "${binaries}"; then
    remove_repack_dir "${temp_dir}"
    trap - EXIT
    return 0
  fi

  # Repack the deb
  if ! dpkg-deb -b "${temp_dir}/pkg" "${deb_file}.new"; then
    echo "  Warning: dpkg-deb -b failed to repack ${deb_file}, skipping"
    remove_repack_dir "${temp_dir}"
    trap - EXIT
    return 1
  fi
  mv "${deb_file}.new" "${deb_file}"

  trap - EXIT
  remove_repack_dir "${temp_dir}"
}

# Post-process rpm package to add additional /usr/bin symlinks.
# The bundler builds the .rpm with `fpm -s dir -t rpm --name <name> -v
# <version> nix bin` and no scripts (nix-utils' buildFakeSingleRPM), so it is
# rebuilt the same way: unpack it (rpm2cpio + cpio), add the links, and run fpm
# on the same top-level directories with the package's own name, version,
# release and architecture.
add_rpm_symlinks() {
  local rpm_file="$1"
  local binaries="$2"
  local temp_dir fields name version release arch

  rpm_file=$(realpath "${rpm_file}")
  temp_dir=$(make_repack_dir rpm_symlinks)
  trap "remove_repack_dir '${temp_dir}'" EXIT

  echo "  Adding symlinks for: ${binaries}"

  if ! fields=$(rpm -qp --queryformat '%{NAME} %{VERSION} %{RELEASE} %{ARCH}' "${rpm_file}"); then
    echo "  Warning: rpm -qp failed on ${rpm_file}, skipping symlink addition"
    remove_repack_dir "${temp_dir}"
    trap - EXIT
    return 1
  fi
  read -r name version release arch <<<"${fields}"

  mkdir -p "${temp_dir}/pkg"
  if ! (cd "${temp_dir}/pkg" && rpm2cpio "${rpm_file}" | cpio -idm --quiet); then
    echo "  Warning: rpm2cpio/cpio failed on ${rpm_file}, skipping symlink addition"
    remove_repack_dir "${temp_dir}"
    trap - EXIT
    return 1
  fi

  if ! link_extra_binaries "${temp_dir}/pkg" "${binaries}"; then
    remove_repack_dir "${temp_dir}"
    trap - EXIT
    return 0
  fi

  local entries=()
  mapfile -t entries < <(cd "${temp_dir}/pkg" && ls -A)
  if ! (cd "${temp_dir}/pkg" && fpm -s dir -t rpm --name "${name}" --version "${version}" \
    --iteration "${release}" --architecture "${arch}" --package "${temp_dir}/repacked.rpm" \
    "${entries[@]}" >/dev/null); then
    echo "  Warning: fpm failed to repack ${rpm_file}, skipping"
    remove_repack_dir "${temp_dir}"
    trap - EXIT
    return 1
  fi
  mv -f "${temp_dir}/repacked.rpm" "${rpm_file}"

  trap - EXIT
  remove_repack_dir "${temp_dir}"
}

# Replace the bundler's output link with a directory holding the repacked
# package, which scripts/collect-linux-artifacts.sh copies like the original.
# The package is repacked from a writable copy; a failed repack keeps the
# bundler's package as it is.
post_process_package() {
  local output="$1"
  local pkg_file pkg_copy

  pkg_file=$(find "$(realpath "${output}")" -name "*.${FORMAT}" -print -quit 2>/dev/null || true)
  if [[ -z "${pkg_file}" ]] || [[ ! -f "${pkg_file}" ]]; then
    echo "  Warning: no .${FORMAT} file under ${output}, skipping symlink addition"
    return 0
  fi

  case "${FORMAT}" in
  deb)
    if ! command -v dpkg-deb >/dev/null 2>&1; then
      echo "  Note: dpkg-deb not available, skipping symlink addition"
      return 0
    fi
    ;;
  rpm)
    if ! command -v rpm2cpio >/dev/null 2>&1 || ! command -v cpio >/dev/null 2>&1 ||
      ! command -v fpm >/dev/null 2>&1; then
      echo "  Note: rpm2cpio, cpio or fpm not available, skipping symlink addition"
      return 0
    fi
    ;;
  esac

  pkg_copy="${output}.pkg.${FORMAT}"
  cp "${pkg_file}" "${pkg_copy}"
  chmod u+w "${pkg_copy}"
  if "add_${FORMAT}_symlinks" "${pkg_copy}" "${ADDITIONAL_BINARIES}"; then
    rm -f "${output}"
    mkdir -p "${output}"
    mv "${pkg_copy}" "${output}/$(basename "${pkg_file}")"
  else
    echo "  Warning: add_${FORMAT}_symlinks failed, keeping original package"
    rm -f "${pkg_copy}"
  fi
}

OUTPUT_LINK="${OUTPUT_LINK:-result-${FORMAT}-${PACKAGE}-nix}"

echo "Building Nix bundler .${FORMAT} package for ${PACKAGE} (self-contained, about 23 MB)..."
nix bundle --bundler ".#${BUNDLER}" ".#${PACKAGE}" -o "${OUTPUT_LINK}"
post_process_package "${OUTPUT_LINK}"
echo "Done. Package created at: ${OUTPUT_LINK}"
