#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build lightweight Linux packages using nfpm from portable Nix binaries.
#
# This script produces the deb/rpm/archlinux/apk packages from portable binaries
# that rely on the system dynamic linker instead of bundling the entire Nix store
# closure. agent-harbor carries the Electron app as well: about 243 MB as a .deb
# (specs/Packaging.md § 2. Native Packages via nfpm gives the sizes).
#
# M17: Lightweight deb/rpm/archlinux/apk Packaging
# ------------------------------------------------
# The lightweight packages:
#   - Use portable binaries (patchelf'd to use system linker)
#   - Declare proper system package dependencies (fuse3)
#   - Bundle only libseccomp.so.2 (not available on older distros)
#
# M20: AI coding agents are in the separate agent-harbor-ai-tools package
#
# The keyring packages, one per format, each the keys its repository is
# signed with; none needs a payload, so building one alone builds nothing
# with Nix:
#   - agent-harbor-archive-keyring, .deb and .rpm only (specs/Packaging.md §
#     "The release key and its keyring package"), and agent-harbor-keyring,
#     Arch only (§ "Signed Arch and Alpine repositories"): their files are
#     built from the trusted OpenPGP keys in packaging/keys/ (or
#     AH_ARCHIVE_KEYS_DIR) by scripts/archive_keyring.py;
#   - agent-harbor-keys, .apk only (same §): the RSA keys of
#     packaging/keys/apk/ (or AH_APK_KEYS_DIR), checked by scripts/apk_keys.py.
#     It is refused while that directory holds no key, so the release cannot
#     build an Alpine repository nobody can verify (packaging/keys/apk/README.md);
#     `apk all` then leaves it out with a warning.
#
# Usage:
#   ./scripts/build-lightweight-packages.sh <format> [package] [output-dir]
#
# Arguments:
#   format      Package format: deb, rpm, archlinux, or apk
#   package     Package to build: agent-harbor, agent-harbor-fs, agent-harbor-ai-tools,
#               agent-harbor-archive-keyring (deb and rpm only),
#               agent-harbor-keyring (archlinux only), agent-harbor-keys (apk
#               only), or all (the format's keyring package with the others)
#   output-dir  Output directory (default: dist/)
#
# Examples:
#   ./scripts/build-lightweight-packages.sh deb
#   ./scripts/build-lightweight-packages.sh rpm agent-harbor-fs
#   ./scripts/build-lightweight-packages.sh archlinux all dist/packages/
#   ./scripts/build-lightweight-packages.sh apk
#
# Prerequisites:
#   - nfpm must be available in PATH (provided by Nix dev shell)
#   - Portable binaries must be built first (via nix build)
#
# Environment Variables:
#   VERSION   - Package version (default: derived from git)
#   ARCH      - Package architecture (default: amd64)
#   AH_BUILD_CHANNEL - dev (default) or release: which flake outputs the
#               channel-bearing payloads (ah, ah-fs-snapshots-daemon,
#               llm-api-proxy) come from. release.yml's build-linux sets
#               release, so the published packages carry release builds.
#   AH_ARCHIVE_KEYS_DIR - the trusted OpenPGP keys the .deb, .rpm and Arch
#               keyring packages carry (default: packaging/keys). Only
#               scripts/build-test-repos.sh sets it, to the throwaway key its
#               test repositories are signed with.
#   AH_APK_KEYS_DIR - the trusted RSA keys agent-harbor-keys carries
#               (default: packaging/keys/apk). Only scripts/build-test-repos.sh
#               sets it, to its throwaway RSA key.
#   AH_CLI_PAYLOAD_DIR - a directory holding the CLI binaries the Electron app
#               carries (ah, ah-fs-snapshots-daemon, llm-api-proxy, oq,
#               ah-mcp-connector); they are taken from it instead of built.
#               build-linux sets it to the app's checked CLI (BPP-M2m).
#
#   $0 --print-payload-attributes prints each payload and the flake attribute
#   it is built from, tab-separated, and builds nothing.
#   $0 --print-payload-sources prints each payload and where it would come
#   from (`dir <path>` from AH_CLI_PAYLOAD_DIR, or `nix <attribute>`),
#   tab-separated, and builds nothing.
#   $0 --print-version prints the package version the other modes would use
#   (VERSION, else `git describe`, normalised), and builds nothing.

set -euo pipefail

# Script directory for relative paths
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

# shellcheck source=lib/build-channel.sh
source "${SCRIPT_DIR}/lib/build-channel.sh"

# Color output helpers
if [[ -t 1 ]] && [[ -z "${NO_COLOR:-}" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  RED=''
  GREEN=''
  YELLOW=''
  BLUE=''
  NC=''
fi

info() { echo -e "${BLUE}[INFO]${NC} $*"; }
success() { echo -e "${GREEN}[OK]${NC} $*"; }
warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }

# Print usage
usage() {
  cat <<EOF
Usage: $0 <format> [package] [output-dir]

Arguments:
  format      Package format: deb, rpm, archlinux, or apk
  package     Package to build: agent-harbor, agent-harbor-fs, agent-harbor-ai-tools,
              agent-harbor-archive-keyring (deb and rpm only),
              agent-harbor-keyring (archlinux only), agent-harbor-keys (apk
              only), or all (default: agent-harbor)
  output-dir  Output directory (default: dist/)

Environment Variables:
  VERSION   - Package version (default: derived from git describe)
  ARCH      - Package architecture (default: amd64)
  AH_ARCHIVE_KEYS_DIR - the keys of agent-harbor-archive-keyring and agent-harbor-keyring (default: packaging/keys)
  AH_APK_KEYS_DIR - the keys of agent-harbor-keys (default: packaging/keys/apk)

Examples:
  $0 deb                           # Build agent-harbor .deb
  $0 rpm agent-harbor-fs           # Build agent-harbor-fs .rpm
  $0 archlinux all dist/packages/  # Build all packages to custom directory
  $0 apk                           # Build agent-harbor .apk
EOF
}

# Verify we're on Linux
check_platform() {
  if [[ "$(uname -s)" != "Linux" ]]; then
    error "Lightweight packaging is only supported on Linux."
    exit 1
  fi
}

# Verify nfpm is available
check_nfpm() {
  if ! command -v nfpm >/dev/null 2>&1; then
    error "nfpm not found in PATH. Enter the Nix dev shell: nix develop"
    exit 1
  fi
}

# Get version from git or environment
# Returns a version string compatible with deb/rpm package managers.
# Package versions must start with a digit (e.g., "1.2.3", not "abc123").
get_version() {
  local version
  if [[ -n "${VERSION:-}" ]]; then
    version="${VERSION}"
  else
    # Capture git output to avoid double printing (condition + body)
    local tag_version
    tag_version=$(git describe --tags --always 2>/dev/null) || true
    if [[ -n "${tag_version}" ]]; then
      version=$(echo "${tag_version}" | sed 's/^v//')
    else
      version="0.1.0"
    fi
  fi

  # Ensure the version starts with a dotted numeric release, MAJOR.MINOR.PATCH
  # (deb and rpm need a leading digit, and nFPM needs more than that).
  # Anything else is a commit hash from `git describe --always`, and gets the
  # prefix "0.0.0+". A hash that starts with a digit is still a hash: nFPM
  # reads a version that is only digits (`8250371856`) as a semantic version
  # and writes it as `8250371856.0.0`, but copies the relation texts of
  # `depends:` as given (`agent-harbor-fs (= 8250371856-1)`), so the .deb
  # could never be installed (release dry run 46298029534, commit 82503718566,
  # "Verify Linux packages in containers": "held broken packages"). A hash
  # such as `9edbf3e434` is not reread that way, only because it has a letter.
  if [[ ! "${version}" =~ ^[0-9]+\.[0-9]+\.[0-9]+ ]]; then
    version="0.0.0+${version}"
  fi

  echo "${version}"
}

# The flake attribute a payload is built from. The channel-bearing binaries
# link the build channel (crates/ah-domain-types/build.rs), and Nix does not
# see AH_BUILD_CHANNEL, so the release channel needs their `-release` outputs
# (nix/packages.nix withReleaseChannel); a dev `ah` in a release package
# reported `<version>-dev (channel dev, ...)`
# (issues/2026-11-13-the-published-linux-portable-ah-reports-version-dev-and-channel-dev-instead-of-the-release-version-and-channel.org).
# oq and ah-mcp-connector link no Agent Harbor crate and have no channel, the
# same selection as scripts/stage-electron-linux-portable-cli.sh; the
# AgentHarborFS, AI-tool and Appium payloads have no `-release` output either.
# CHANNEL_SUFFIX is set by main from ah_build_channel_suffix.
CHANNELLED_PAYLOADS="ah ah-fs-snapshots-daemon llm-api-proxy"
PAYLOADS="ah ah-fs-snapshots-daemon llm-api-proxy agentharborfs-fuse agentharborfs-daemon agentharborfs-interpose-shim oq ah-mcp-connector ai-coding-agents"
payload_attribute() {
  local payload="$1"
  if [[ " ${CHANNELLED_PAYLOADS} " == *" ${payload} "* ]]; then
    printf '%s-portable%s\n' "${payload}" "${CHANNEL_SUFFIX}"
  else
    printf '%s-portable\n' "${payload}"
  fi
}

# Build one payload's flake output, rooted in the staging directory, and
# print its store path.
build_payload() {
  local staging_dir="$1" attribute
  attribute="$(payload_attribute "$2")"
  nix build ".#${attribute}" --print-out-paths --out-link "${staging_dir}/.gcroots/${attribute}"
}

# The payloads the Electron Linux app also carries, in its resources/cli/.
# When AH_CLI_PAYLOAD_DIR names a directory, these are taken from it instead
# of being built: release.yml's build-linux points it at the app's own CLI,
# which `just unpack-electron-linux-x64-app` extracts from the
# electron-linux-x64-app artifact and checks against the manifest's SHA-256
# of each file. The unified packages then carry the CLI bytes the app was
# built with by construction. Built again here, ah-portable-release had
# other bytes than the app's, and the unified-package check failed v0.6.18
# (issues/2026-12-07-ah-portable-release-is-not-byte-reproducible.org;
# specs/Packaging.md § "WebUI embedding and verification", Build contract).
# A named directory that lacks one of them is refused, never filled in by a
# build.
APP_CLI_PAYLOADS="ah ah-fs-snapshots-daemon llm-api-proxy oq ah-mcp-connector"

# Where a single-binary payload comes from: `dir<TAB><path>` when
# AH_CLI_PAYLOAD_DIR supplies it, else `nix<TAB><flake attribute>`. Exits 1
# when AH_CLI_PAYLOAD_DIR is set and lacks an executable regular file for
# one of APP_CLI_PAYLOADS.
payload_source() {
  local payload="$1"
  if [[ -n "${AH_CLI_PAYLOAD_DIR:-}" && " ${APP_CLI_PAYLOADS} " == *" ${payload} "* ]]; then
    local file="${AH_CLI_PAYLOAD_DIR}/${payload}"
    if [[ ! -f "${file}" || -L "${file}" || ! -x "${file}" ]]; then
      error "AH_CLI_PAYLOAD_DIR has no executable regular file ${payload}: ${AH_CLI_PAYLOAD_DIR}"
      return 1
    fi
    printf 'dir\t%s\n' "${file}"
  else
    printf 'nix\t%s\n' "$(payload_attribute "${payload}")"
  fi
}

# Stage the single-binary payload <name> into <staging>/bin/, from
# AH_CLI_PAYLOAD_DIR or from its Nix build (payload_source).
stage_binary_payload() {
  local staging_dir="$1" payload="$2" source kind location output
  source="$(payload_source "${payload}")" || exit 1
  kind="${source%%$'\t'*}"
  location="${source#*$'\t'}"
  if [[ "${kind}" == dir ]]; then
    info "  ${payload}: from ${location}"
    cp "${location}" "${staging_dir}/bin/${payload}"
  else
    output="$(build_payload "${staging_dir}" "${payload}")"
    cp "${output}/bin/${payload}" "${staging_dir}/bin/"
  fi
}

# Collect portable binaries from Nix store
# Creates a staging directory with all required files for packaging
collect_binaries() {
  local staging_dir="$1"

  info "Collecting portable binaries..."

  mkdir -p "${staging_dir}/bin" "${staging_dir}/lib" "${staging_dir}/.gcroots"

  # Build all required portable packages via Nix.
  # Use --out-link inside ${staging_dir}/.gcroots to register GC roots for the
  # lifetime of the staging directory, and copy each artifact immediately after
  # building so that concurrent runner disk reclamation (nix-collect-garbage)
  # cannot delete unreferenced store paths before they are staged.
  info "Building and collecting portable binaries via Nix..."

  # Agent Harbor core binaries
  stage_binary_payload "${staging_dir}" ah
  stage_binary_payload "${staging_dir}" ah-fs-snapshots-daemon

  local agentharborfs_portable
  agentharborfs_portable=$(build_payload "${staging_dir}" agentharborfs-fuse)
  cp "${agentharborfs_portable}/bin/agentharborfs-fuse" "${staging_dir}/bin/"

  local agentharborfs_daemon_portable
  agentharborfs_daemon_portable=$(build_payload "${staging_dir}" agentharborfs-daemon)
  cp "${agentharborfs_daemon_portable}/bin/agentharborfs-daemon" "${staging_dir}/bin/"

  local agentharborfs_interpose_shim_portable
  agentharborfs_interpose_shim_portable=$(build_payload "${staging_dir}" agentharborfs-interpose-shim)
  cp "${agentharborfs_interpose_shim_portable}/lib/libagentharborfs_interpose_shim.so" "${staging_dir}/lib/"

  # LLM API proxy
  stage_binary_payload "${staging_dir}" llm-api-proxy

  # oq, the Org query/schema CLI the TypeScript plan readers run, at the
  # revision Cargo.lock pins for org-query (static musl). It ships beside `ah`,
  # which names it in AH_OQ_BIN for the processes it starts.
  stage_binary_payload "${staging_dir}" oq

  # The built-in SaaS connector server (static musl, built without the
  # test-only `test-hooks` feature). It ships beside `ah`, the only place the
  # Connector Tool Gateway starts it from (decision S,
  # specs/Department-SaaS-Connectors.md § The connector server).
  stage_binary_payload "${staging_dir}" ah-mcp-connector

  # AI coding tools
  local ai_tools_portable
  ai_tools_portable=$(build_payload "${staging_dir}" ai-coding-agents)
  cp "${ai_tools_portable}/bin/codex" "${staging_dir}/bin/"
  cp "${ai_tools_portable}/bin/codex-acp" "${staging_dir}/bin/"
  cp "${ai_tools_portable}/bin/claude-code-acp" "${staging_dir}/bin/"
  # ai-coding-agents-portable is a symlink join: every entry of its
  # lib/claude-code-acp tree is a link into claude-code-acp-portable's store
  # path. A plain `cp -r` keeps those links, which dangle on any host without
  # that store path (the 0.6.0 ai-tools packages shipped ~5,650 of them), so
  # dereference (-L) and stage the files themselves. The copies inherit the
  # store's read-only modes; make them writable so the staging dir can be
  # removed.
  mkdir -p "${staging_dir}/lib/claude-code-acp"
  cp -rL "${ai_tools_portable}/lib/claude-code-acp/"* "${staging_dir}/lib/claude-code-acp/"
  chmod -R u+w "${staging_dir}/lib/claude-code-acp"

  # Appium desktop automation server. This is a Node.js payload, not an ELF
  # binary, so stage it as versioned package data and use the target system's
  # nodejs dependency at runtime.
  local nix_system appium_package
  nix_system=$(nix eval --raw --impure --expr 'builtins.currentSystem')
  appium_package=$(nix build ".#legacyPackages.${nix_system}.appium" --print-out-paths --out-link "${staging_dir}/.gcroots/appium")
  mkdir -p "${staging_dir}/lib/appium"
  cp -r "${appium_package}/lib/appium/"* "${staging_dir}/lib/appium/"
  chmod -R u+w "${staging_dir}/lib/appium"
  sed -i '1s|^#!.*node$|#!/usr/bin/env node|' \
    "${staging_dir}/lib/appium/node_modules/appium/index.js"
  cat >"${staging_dir}/bin/appium" <<'EOF'
#!/usr/bin/env sh
set -eu

case "$0" in
/*) self="$0" ;;
*) self="$(command -v -- "$0")" ;;
esac

bin_dir="$(CDPATH= cd -- "$(dirname -- "$self")" && pwd -P)"
exec node "$bin_dir/../lib/appium/node_modules/appium/index.js" "$@"
EOF
  chmod 0755 "${staging_dir}/bin/appium"

  # The AgentHarborFS interpose shim is a versioned library payload. It is loaded
  # into sandboxed child processes with LD_PRELOAD and must move through the
  # same activation-store lifecycle as binaries.

  success "Binaries collected to ${staging_dir}"

  # Show sizes for verification
  info "Binary sizes:"
  ls -lh "${staging_dir}/bin/" | tail -n +2 | while read -r line; do
    echo "      ${line}"
  done
}

# The architecture-independent packages of the repositories' signing keys,
# and the one format each is built in.
KEYRING_PACKAGE="agent-harbor-archive-keyring"
PACMAN_KEYRING_PACKAGE="agent-harbor-keyring"
APK_KEYS_PACKAGE="agent-harbor-keys"
KEYRING_PACKAGES="${KEYRING_PACKAGE} ${PACMAN_KEYRING_PACKAGE} ${APK_KEYS_PACKAGE}"

# keyring_package_for FORMAT: the keyring package built in FORMAT.
keyring_package_for() {
  case "$1" in
  deb | rpm) echo "${KEYRING_PACKAGE}" ;;
  archlinux) echo "${PACMAN_KEYRING_PACKAGE}" ;;
  apk) echo "${APK_KEYS_PACKAGE}" ;;
  esac
}

# Build the OpenPGP keyring packages' files into <staging>/keyring/ from the
# trusted keys (AH_ARCHIVE_KEYS_DIR, default packaging/keys/): the .deb and
# .rpm keyrings, and the Arch package's agent-harbor.gpg, -trusted and
# -revoked. archive_keyring.py refuses a keys directory that breaks its rules
# (one <FINGERPRINT>.asc file per key), so a misnamed or foreign file stops
# the build.
collect_keyring() {
  local staging_dir="$1"
  local keys_dir="${AH_ARCHIVE_KEYS_DIR:-${PROJECT_ROOT}/packaging/keys}"
  info "Building the archive keyring from ${keys_dir}..."
  python3 -I "${SCRIPT_DIR}/archive_keyring.py" build "${keys_dir}" "${staging_dir}/keyring" >/dev/null
  python3 -I "${SCRIPT_DIR}/archive_keyring.py" build-pacman "${keys_dir}" "${staging_dir}/keyring" >/dev/null
  info "  trusted keys: $(python3 -I "${SCRIPT_DIR}/archive_keyring.py" fingerprints "${keys_dir}" | tr '\n' ' ')"
}

# apk_keys_dir: the trusted RSA keys of the Alpine repository.
apk_keys_dir() {
  printf '%s\n' "${AH_APK_KEYS_DIR:-${PROJECT_ROOT}/packaging/keys/apk}"
}

# apk_key_names: the key files of apk_keys_dir, one per line, or nothing.
# apk_keys.py refuses a directory that breaks its rules (a file that is not
# README.md or a <keyname>.rsa.pub 4096-bit RSA public key), and that stops
# the build.
apk_key_names() {
  python3 -I "${SCRIPT_DIR}/apk_keys.py" names "$(apk_keys_dir)"
}

# Copy the Alpine repository's key files, and nothing else, into
# <staging>/apk-keys/, the directory the agent-harbor-keys config globs.
# Refuses a keys directory without a key: the package would install nothing,
# and the repository could not be verified.
collect_apk_keys() {
  local staging_dir="$1" keys_dir names name
  keys_dir="$(apk_keys_dir)"
  names="$(apk_key_names)" || exit 1
  if [[ -z "${names}" ]]; then
    error "${keys_dir} holds no <keyname>.rsa.pub key, so ${APK_KEYS_PACKAGE} cannot be built: copy infra's minted public key into it (packaging/keys/apk/README.md)"
    exit 1
  fi
  mkdir -p "${staging_dir}/apk-keys"
  while IFS= read -r name; do
    cp "${keys_dir}/${name}" "${staging_dir}/apk-keys/${name}"
  done <<<"${names}"
  info "  Alpine repository keys: $(tr '\n' ' ' <<<"${names}")"
}

# Build a single package
build_package() {
  local format="$1"
  local package="$2"
  local output_dir="$3"
  local staging_dir="$4"
  local version="$5"
  local arch="${ARCH:-amd64}"

  local config_file="${PROJECT_ROOT}/packaging/nfpm/${package}.yaml"

  if [[ ! -f "${config_file}" ]]; then
    error "nfpm config not found: ${config_file}"
    return 1
  fi

  info "Building ${package}.${format}..."

  # Set environment variables for config expansion
  local VERSION="${version}"
  local ARCH="${arch}"
  local BINDIR="${staging_dir}/bin"
  local LIBDIR="${staging_dir}/lib"
  local SCRIPTS_DIR="${PROJECT_ROOT}/packaging/nfpm/scripts"
  local LAUNCHER_DIR="${PROJECT_ROOT}/packaging/nfpm/launchers"
  local SYSTEMD_DIR="${PROJECT_ROOT}/packaging/systemd"
  # APR-AREQ6: the polkit action that confirms the person on Linux.
  local POLKIT_DIR="${PROJECT_ROOT}/packaging/linux/polkit"
  # IS-M6: the OpenRC service the .apk installs (packager: apk in the configs).
  local OPENRC_DIR="${PROJECT_ROOT}/packaging/openrc"
  # M3: ah-lib standard library directory
  local AHLIB_DIR="${PROJECT_ROOT}/ah-lib"
  # M2: Electron app and desktop entry directories.
  # Bundle ONLY the unpacked app for THIS architecture — never the whole
  # electron-app/release/ tree, which also contains the *other* arch's unpacked
  # app plus the nested AppImage/.deb/.rpm installers (~4x the size, and shipping
  # installers inside a package is nonsensical). electron-builder writes to
  # electron-app/release/<app-version>/{linux-unpacked,linux-arm64-unpacked}.
  local ELECTRON_DIR="" _electron_unpacked
  case "${arch}" in
  arm64 | aarch64) _electron_unpacked="linux-arm64-unpacked" ;;
  *) _electron_unpacked="linux-unpacked" ;;
  esac
  # Only the agent-harbor package references ${ELECTRON_DIR}; the fs and
  # ai-tools packages build *before* the Electron app exists. Guard the find with a
  # dir-existence check (and `|| true`): under this script's `set -euo pipefail`, a
  # find over a missing electron-app/release/ exits non-zero and would abort the
  # whole script before nfpm runs — which is what broke the first (fs) package.
  if [[ -d "${PROJECT_ROOT}/electron-app/release" ]]; then
    ELECTRON_DIR=$(find "${PROJECT_ROOT}/electron-app/release" -mindepth 2 -maxdepth 2 \
      -type d -name "${_electron_unpacked}" 2>/dev/null | sort | tail -1 || true)
  fi
  if [[ -z "${ELECTRON_DIR}" ]]; then
    # Fallback (e.g. electron not built): point at the release root so nfpm emits
    # a clear missing-source error rather than silently expanding to an empty var.
    ELECTRON_DIR="${PROJECT_ROOT}/electron-app/release"
  else
    # nfpm packages a `tree` with the modes the source has, and the unpacked app
    # arrives from the build with directories at 0711 and files such as
    # resources/app.asar at 0600, which only root can read. electron-builder's
    # own .deb went through fpm, which normalised them; the nFPM package did not,
    # so an ordinary user could not open app.asar and the app exited with status 1
    # (release dry run 45219458527, "Verify Linux packages in containers",
    # FILE_ERROR_ACCESS_DENIED). a+rX gives everyone read, and execute where the
    # file is already executable or is a directory, and removes nothing.
    chmod -R a+rX "${ELECTRON_DIR}"
    if [[ "${package}" == agent-harbor ]]; then
      # The app's copies of the CLI become relative links to this package's
      # bin/ payloads (BPP-M2p size follow-up; scripts/stage-nfpm-electron-tree.sh).
      # The names are the config's own ${BINDIR} sources, so a payload added
      # there is linked without a second list. The staged copy is a
      # copy-on-write clone where the filesystem has one; electron-builder's
      # tree itself is left as built, since the AppImage and the
      # electron-linux-x64-app manifest are made from it.
      local staged_electron="${staging_dir}/electron/${_electron_unpacked}"
      if [[ ! -d "${staged_electron}" ]]; then
        local -a own_payloads
        mapfile -t own_payloads < <(sed -n 's|^  - src: \${BINDIR}/\(.*\)$|\1|p' "${config_file}")
        "${SCRIPT_DIR}/stage-nfpm-electron-tree.sh" "${ELECTRON_DIR}" "${staged_electron}" "${own_payloads[@]}"
      fi
      ELECTRON_DIR="${staged_electron}"
    fi
  fi
  local DESKTOP_DIR="${PROJECT_ROOT}/packaging/nfpm/desktop"
  # The keyring packages' files, built by collect_keyring and
  # collect_apk_keys into the staging dir.
  local KEYRING_DIR="${staging_dir}/keyring"
  local APK_KEYS_DIR="${staging_dir}/apk-keys"

  # nfpm only expands env vars at top level, not in contents[].src paths.
  # Use sed to expand the specific variables we use in the config.
  local expanded_config
  expanded_config=$(mktemp -t nfpm-config.XXXXXX.yaml)
  sed -e "s|\${VERSION}|${VERSION}|g" \
    -e "s|\${ARCH}|${ARCH}|g" \
    -e "s|\${BINDIR}|${BINDIR}|g" \
    -e "s|\${LIBDIR}|${LIBDIR}|g" \
    -e "s|\${SCRIPTS_DIR}|${SCRIPTS_DIR}|g" \
    -e "s|\${LAUNCHER_DIR}|${LAUNCHER_DIR}|g" \
    -e "s|\${SYSTEMD_DIR}|${SYSTEMD_DIR}|g" \
    -e "s|\${POLKIT_DIR}|${POLKIT_DIR}|g" \
    -e "s|\${OPENRC_DIR}|${OPENRC_DIR}|g" \
    -e "s|\${AHLIB_DIR}|${AHLIB_DIR}|g" \
    -e "s|\${ELECTRON_DIR}|${ELECTRON_DIR}|g" \
    -e "s|\${DESKTOP_DIR}|${DESKTOP_DIR}|g" \
    -e "s|\${KEYRING_DIR}|${KEYRING_DIR}|g" \
    -e "s|\${APK_KEYS_DIR}|${APK_KEYS_DIR}|g" \
    "${config_file}" >"${expanded_config}"

  # Build the package
  nfpm package \
    --config "${expanded_config}" \
    --packager "${format}" \
    --target "${output_dir}/"

  rm -f "${expanded_config}"

  # Find the generated package. The keyring packages are architecture-independent:
  # nFPM names them `all` in the .deb, `noarch` in the .rpm and .apk, and `any`
  # in the Arch package.
  local pkg_file deb_arch="${arch}" rpm_arch="${arch}"
  if [[ " ${KEYRING_PACKAGES} " == *" ${package} "* ]]; then
    deb_arch="all"
    rpm_arch="noarch"
  fi
  case "${format}" in
  deb)
    pkg_file=$(find "${output_dir}" -name "${package}_${version}*_${deb_arch}.deb" -type f -print -quit 2>/dev/null || true)
    ;;
  rpm)
    pkg_file=$(find "${output_dir}" -name "${package}-${version}*.${rpm_arch}.rpm" -type f -print -quit 2>/dev/null || true)
    ;;
  archlinux)
    # Arch Linux packages use .pkg.tar.zst extension
    pkg_file=$(find "${output_dir}" -name "${package}-${version}*.pkg.tar.zst" -type f -print -quit 2>/dev/null || true)
    ;;
  apk)
    # Alpine packages use .apk extension
    pkg_file=$(find "${output_dir}" -name "${package}_${version}*.apk" -type f -print -quit 2>/dev/null || true)
    ;;
  esac

  if [[ -n "${pkg_file}" ]] && [[ -f "${pkg_file}" ]]; then
    local size
    size=$(du -h "${pkg_file}" | cut -f1)
    success "Built ${pkg_file} (${size})"
  else
    warn "Package built but file not found in ${output_dir}"
  fi
}

# Main entry point
main() {
  local format="${1:-}"
  local package="${2:-agent-harbor}"
  local output_dir="${3:-dist}"

  # Resolve the channel before anything is built: an unknown value exits 2.
  CHANNEL_SUFFIX="$(ah_build_channel_suffix)" || exit 2

  if [[ "${format}" == "--print-version" ]]; then
    get_version
    return 0
  fi

  if [[ "${format}" == "--print-payload-attributes" ]]; then
    local payload
    for payload in ${PAYLOADS}; do
      printf '%s\t%s\n' "${payload}" "$(payload_attribute "${payload}")"
    done
    return 0
  fi

  # Where each payload would come from (payload_source), building nothing.
  if [[ "${format}" == "--print-payload-sources" ]]; then
    local payload source
    for payload in ${PAYLOADS}; do
      source="$(payload_source "${payload}")" || exit 1
      printf '%s\t%s\n' "${payload}" "${source}"
    done
    return 0
  fi

  # Validate arguments
  if [[ -z "${format}" ]]; then
    error "Missing required argument: format"
    usage
    exit 1
  fi

  case "${format}" in
  deb | rpm | archlinux | apk) ;;
  *)
    error "Unsupported format: ${format}. Use 'deb', 'rpm', 'archlinux', or 'apk'."
    exit 1
    ;;
  esac

  local valid_packages="agent-harbor agent-harbor-fs agent-harbor-ai-tools ${KEYRING_PACKAGES} all"
  if [[ ! " ${valid_packages} " =~ " ${package} " ]]; then
    error "Unknown package: ${package}"
    echo "Valid packages: ${valid_packages}" >&2
    exit 1
  fi
  # Each keyring package is built in its own format only.
  local format_keyring
  format_keyring="$(keyring_package_for "${format}")"
  if [[ " ${KEYRING_PACKAGES} " == *" ${package} "* && "${package}" != "${format_keyring}" ]]; then
    error "${package} is not built as ${format}: the ${format} keyring package is ${format_keyring}"
    exit 1
  fi
  # `apk all` builds agent-harbor-keys only when there is a key to put in it
  # (the release builds it on its own, and fails without one).
  local with_keyring=true apk_names=""
  if [[ "${package}" == all && "${format}" == apk ]]; then
    apk_names="$(apk_key_names)" || exit 1
  fi
  if [[ "${package}" == all && "${format}" == apk && -z "${apk_names}" ]]; then
    warn "$(apk_keys_dir) holds no key: ${APK_KEYS_PACKAGE} is not built (packaging/keys/apk/README.md)"
    with_keyring=false
  fi

  # Check prerequisites
  check_platform
  check_nfpm

  # Create output directory
  mkdir -p "${output_dir}"

  # Get version
  local version
  version=$(get_version)
  info "Building version: ${version}"

  # Create staging directory for binaries
  local staging_dir
  staging_dir=$(mktemp -d -t agent-harbor-staging.XXXXXX)
  # Files copied from Nix store are read-only; ensure write permissions before cleanup
  trap "chmod -R u+w '${staging_dir}' 2>/dev/null; rm -rf '${staging_dir}'" EXIT

  # Collect binaries (a keyring package alone needs none) and the keys.
  if [[ " ${KEYRING_PACKAGES} " != *" ${package} "* ]]; then
    collect_binaries "${staging_dir}"
  fi
  if [[ "${package}" == "${format_keyring}" || ("${package}" == all && "${with_keyring}" == true) ]]; then
    if [[ "${format}" == apk ]]; then
      collect_apk_keys "${staging_dir}"
    else
      collect_keyring "${staging_dir}"
    fi
  fi

  # Build packages
  if [[ "${package}" == "all" ]]; then
    # Build in dependency order: the components, then agent-harbor, which
    # depends on them at its own version (on the format's keyring package
    # too). The CLI-only agent-harbor-cli is retired (BPP-M2p,
    # specs/Packaging.md PKG-AREQ10).
    if [[ "${with_keyring}" == true ]]; then
      build_package "${format}" "${format_keyring}" "${output_dir}" "${staging_dir}" "${version}"
    fi
    build_package "${format}" "agent-harbor-fs" "${output_dir}" "${staging_dir}" "${version}"
    build_package "${format}" "agent-harbor-ai-tools" "${output_dir}" "${staging_dir}" "${version}"
    build_package "${format}" "agent-harbor" "${output_dir}" "${staging_dir}" "${version}"
    echo ""
    success "All packages built successfully in ${output_dir}/"
  else
    build_package "${format}" "${package}" "${output_dir}" "${staging_dir}" "${version}"
  fi

  # Show output directory contents
  echo ""
  info "Output directory contents:"
  local file_pattern
  case "${format}" in
  archlinux)
    file_pattern="*.pkg.tar.zst"
    ;;
  *)
    file_pattern="*.${format}"
    ;;
  esac
  ls -lh "${output_dir}"/${file_pattern} 2>/dev/null | while read -r line; do
    echo "      ${line}"
  done
}

main "$@"
