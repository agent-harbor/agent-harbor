#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words dearmor keyrings
#
# Agent Harbor native package installation backend
# Installs Agent Harbor with the system package manager (APT, DNF/YUM, APK,
# Pacman) on Linux, and from the DMG on macOS. install/install.sh sources it;
# run directly, it installs the native packages on its own.
#
# Usage:
#   ./install-native.sh
#   DRY_RUN=true ./install-native.sh

set -euo pipefail

# >>> install-dev-only: the bundler (scripts/bundle-install-script.sh) drops
# this block, because the bundle already holds lib/common.sh.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"
# The repository keys this installer trusts. The bundle carries them as a
# constant the bundler generates from packaging/keys/ (or from its --keys-dir);
# run from the source tree, they are the names of the key files there, each
# <FINGERPRINT>.asc, a name scripts/archive_keyring.py checks against the key
# the file holds. AH_INSTALL_KEYS_DIR points the source-tree run at another
# directory; the bundle reads no such variable.
ARCHIVE_KEYRING_FINGERPRINTS=""
for _key_file in "${AH_INSTALL_KEYS_DIR:-${SCRIPT_DIR}/../packaging/keys}"/*.asc; do
  _key_name="$(basename "$_key_file" .asc)"
  if [[ "$_key_name" =~ ^[0-9A-F]{40}$ ]]; then
    ARCHIVE_KEYRING_FINGERPRINTS="${ARCHIVE_KEYRING_FINGERPRINTS:+$ARCHIVE_KEYRING_FINGERPRINTS }${_key_name}"
  fi
done
# The Alpine keys, `<keyname>.rsa.pub=<SHA-256>` words: the bundle's constant
# is generated from packaging/keys/apk/ by scripts/apk_keys.py, which checks
# each key; from the source tree they are the SHA-256 of the files there.
APK_KEY_PINS=""
for _key_file in "${AH_INSTALL_KEYS_DIR:-${SCRIPT_DIR}/../packaging/keys}"/apk/*.rsa.pub; do
  [[ -f "$_key_file" ]] || continue
  _key_sum="$(sha256sum "$_key_file")"
  APK_KEY_PINS="${APK_KEY_PINS:+$APK_KEY_PINS }$(basename "$_key_file")=${_key_sum%% *}"
done
unset _key_file _key_name _key_sum
# <<< install-dev-only

# ============================================================================
# Configuration
# ============================================================================

# Repository URLs (can be overridden via environment; the tests do)
APT_REPO_URL="${APT_REPO_URL:-https://apt.agent-harbor.com}"
YUM_REPO_URL="${YUM_REPO_URL:-https://yum.agent-harbor.com}"
ARCH_REPO_URL="${ARCH_REPO_URL:-https://arch.agent-harbor.com}"
APK_REPO_URL="${APK_REPO_URL:-https://apk.agent-harbor.com}"
MACOS_DMG_BASE_URL="${MACOS_DMG_BASE_URL:-https://downloads.agent-harbor.com/macos}"

# The Alpine branch the APK repository is published for
# (scripts/build-alpine-repo.sh: ${APK_REPO_URL}/<branch>/main/<arch>).
APK_ALPINE_BRANCH="${APK_ALPINE_BRANCH:-v3.19}"

# There is no switch that skips a key or a signature, in production or in a
# test: every route checks the repository's signatures with the keys this
# installer pins (specs/Packaging.md § "The release key and its keyring
# package", § "Signed Arch and Alpine repositories"). The tests sign their
# repositories with throwaway keys and bundle the installer pinned to them
# (scripts/bundle-install-script.sh --keys-dir).

# ============================================================================
# Install plans, one per package manager (see run_install_plan in common.sh)
# ============================================================================

# The prerequisites step every Linux plan starts with: installs what
# missing_prerequisites finds missing, with PM's install command.
plan_prerequisites() {
  local pm="$1" missing
  missing="$(missing_prerequisites "$pm")"
  [[ -n "$missing" ]] || return 0
  # shellcheck disable=SC2086 # the package names are separate words
  case "$pm" in
  apt)
    as_root apt-get update
    as_root apt-get install -y $missing
    ;;
  dnf | yum) as_root "$pm" install -y $missing ;;
  apk) as_root apk add $missing ;;
  pacman) as_root pacman -S --needed --noconfirm $missing ;;
  esac
}

# APT (the Debian family). The keyring the repository serves is checked and
# written to the keyring package's path (bootstrap_keyring), the source names
# that file in signed-by=, and the keyring package is installed by name, so
# it takes the file over and is never autoremoved while the source names it
# (specs/Packaging.md § "The release key and its keyring package").
plan_apt() {
  plan_prerequisites apt
  bootstrap_keyring apt "${APT_REPO_URL}/agent-harbor-archive-keyring.pgp" "$APT_KEYRING_PATH"
  write_root_file /etc/apt/sources.list.d/agent-harbor.list \
    "deb [signed-by=${APT_KEYRING_PATH}] ${APT_REPO_URL} stable main"
  as_root apt-get update
  as_root apt-get install -y "$KEYRING_PACKAGE" "$PACKAGE" tmux
}

# DNF, or YUM where there is no DNF (the Fedora and RHEL families). The same
# bootstrap writes the armoured keyring to the keyring package's path, which
# the .repo names in gpgkey=. No `rpm --import`: DNF imports the keys from
# that file the first time it checks a signature, which -y confirms.
plan_rpm() {
  local pm
  pm="$(detect_package_manager rhel)"
  plan_prerequisites "$pm"
  bootstrap_keyring "$pm" "${YUM_REPO_URL}/agent-harbor-archive-keyring.asc" "$RPM_KEYRING_PATH"
  write_root_file /etc/yum.repos.d/agent-harbor.repo "[agent-harbor]
name=Agent Harbor Repository
baseurl=${YUM_REPO_URL}
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=file://${RPM_KEYRING_PATH}
metadata_expire=1h
type=rpm-md"
  # `install` installs what is missing and leaves an installed package as it
  # is; `upgrade` then brings it to the repository's release.
  as_root "$pm" install -y "$KEYRING_PACKAGE" "$PACKAGE" tmux
  as_root "$pm" upgrade -y "$PACKAGE"
}

# pacman_conf_section NAME: the [NAME] section of /etc/pacman.conf, from its
# header up to the next section header (a command substitution drops the
# trailing blank lines).
# pacman_conf_without_section NAME: the rest of the file. A section runs to
# the next `[...]` header (pacman.conf(5), "Repository Sections").
pacman_conf_section() {
  awk -v want="[$1]" '/^\[/ { inside = ($0 == want) } inside' /etc/pacman.conf
}
pacman_conf_without_section() {
  awk -v want="[$1]" '/^\[/ { inside = ($0 == want) } !inside' /etc/pacman.conf
}

# Pacman (the Arch family). The keys the repository serves are checked
# against the pinned fingerprints and added to pacman's keyring
# (bootstrap_pacman_keyring), the section requires signatures on the
# database and every package, and agent-harbor-keyring is installed by name,
# so it keeps the keys current (specs/Packaging.md § "Signed Arch and Alpine
# repositories"). The repository is laid out as
# ${ARCH_REPO_URL}/<arch>/agent-harbor.db (scripts/build-arch-repo.sh), so the
# Server line ends in /$arch; pacman expands $arch itself
# (https://man.archlinux.org/man/pacman.conf.5#REPOSITORY_SECTIONS).
plan_pacman() {
  plan_prerequisites pacman
  local section rest
  bootstrap_pacman_keyring "${ARCH_REPO_URL}/agent-harbor-archive-keyring.asc"
  # shellcheck disable=SC2016 # $arch is pacman's variable, written literally
  section="[agent-harbor]
SigLevel = Required DatabaseRequired
Server = ${ARCH_REPO_URL}/"'$arch'
  if ! grep -q '^\[agent-harbor\]' /etc/pacman.conf 2>/dev/null; then
    write_root_file --append /etc/pacman.conf "
${section}"
  elif [[ "$(pacman_conf_section agent-harbor)" != "$section" ]]; then
    # A section another install wrote, such as the v0.6.17 installer's
    # `SigLevel = Optional TrustAll`: the whole section is replaced, so the
    # re-run leaves exactly the one this script writes.
    rest="$(pacman_conf_without_section agent-harbor)"
    write_root_file /etc/pacman.conf "${rest}

${section}"
  fi
  # One full upgrade that also installs the packages: Arch does not support
  # partial upgrades
  # (https://wiki.archlinux.org/title/System_maintenance#Partial_upgrades_are_unsupported),
  # and this upgrades an installed agent-harbor with the rest of the system.
  as_root pacman -Syu --needed --noconfirm "$PACMAN_KEYRING_PACKAGE" "$PACKAGE" tmux
}

# APK (Alpine). Each pinned key is downloaded from ${APK_REPO_URL}/keys/,
# checked against its pinned SHA-256 and written to /etc/apk/keys/ while no
# package owns it (bootstrap_apk_keys); apk verifies the repository's signed
# index with the keys there (https://wiki.alpinelinux.org/wiki/Apk_spec), and
# agent-harbor-keys, installed by name, takes the files over. The repository
# is ${APK_REPO_URL}/<branch>/main. Without a pinned key the route stops
# before any change (require_apk_key_pins).
plan_apk() {
  local repo_line="${APK_REPO_URL}/${APK_ALPINE_BRANCH}/main"
  require_apk_key_pins
  plan_prerequisites apk
  bootstrap_apk_keys
  if ! grep -qxF "$repo_line" /etc/apk/repositories 2>/dev/null; then
    write_root_file --append /etc/apk/repositories "$repo_line"
  fi
  as_root apk update
  # --upgrade: an installed agent-harbor is upgraded, not left as it is.
  as_root apk add --upgrade "$APK_KEYS_PACKAGE" "$PACKAGE" tmux
}

# Build the public macOS DMG URL for the selected architecture.
get_macos_dmg_url() {
  local arch="$1"
  local base_url="${MACOS_DMG_BASE_URL%/}"

  if [[ "${VERSION}" == "latest" ]]; then
    echo "${base_url}/latest/AgentHarbor-latest-${arch}.dmg"
  else
    local v="${VERSION#v}"
    echo "${base_url}/v${v}/AgentHarbor-${v}-${arch}.dmg"
  fi
}

# Install on macOS by downloading the signed/notarized DMG and deploying the
# .app bundle to /Applications. Homebrew is still used for tmux.
install_macos() {
  step "Installing on macOS (DMG app bundle)"

  # Homebrew is still used to install tmux dependency.
  if ! has_cmd brew; then
    die "Homebrew is required to install tmux on macOS. Please install it first:\n  /bin/bash -c \"\$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\""
  fi

  local arch
  arch=$(detect_macos_arch)
  case "$arch" in
  arm64) ;;
  x86_64) die "$INTEL_MACOS_MESSAGE" ;;
  *) die "Unsupported macOS architecture: ${arch}" ;;
  esac

  local dmg_url
  dmg_url=$(get_macos_dmg_url "$arch")

  local commands="brew install tmux
curl -fsSL ${dmg_url} -o /tmp/AgentHarbor.dmg
hdiutil attach /tmp/AgentHarbor.dmg
cp -R 'Agent Harbor.app' '/Applications/Agent Harbor.app.new'
mv '/Applications/Agent Harbor.app' '/Applications/Agent Harbor.app.previous.<timestamp>' || true
mv '/Applications/Agent Harbor.app.new' '/Applications/Agent Harbor.app'
ln -sf '/Applications/Agent Harbor.app/Contents/Resources/cli/ah-launcher' /usr/local/bin/ah"

  if [[ "$DRY_RUN" == "true" ]]; then
    step "Dry run: the macOS installation would run these commands"
    printf '%s\n' "$commands"
    return 0
  fi

  if ! confirm_package_manager_install "macOS" "macOS native installer (DMG app bundle + Homebrew tmux)" "$commands"; then
    warn "macOS installation declined by user"
    return 1
  fi

  if brew list tmux >/dev/null 2>&1; then
    info "tmux already installed"
  else
    info "Installing tmux with Homebrew..."
    brew install tmux
  fi

  local tmpdir cleanup_cmd
  tmpdir=$(mktemp -d)
  cleanup_cmd=$(printf 'rm -rf %q' "$tmpdir")
  trap "$cleanup_cmd" RETURN

  local dmg_path="${tmpdir}/AgentHarbor.dmg"

  info "Downloading Agent Harbor DMG..."
  if ! fetch_to "$dmg_url" "$dmg_path"; then
    warn "Failed to download DMG: ${dmg_url}"
    return 1
  fi

  info "Mounting DMG..."
  local mount_point
  mount_point=$(hdiutil attach "$dmg_path" -nobrowse -readonly 2>/dev/null |
    awk -F'\t' '/Apple_HFS/ {print $NF}')

  if [[ -z "$mount_point" ]]; then
    warn "Failed to mount DMG"
    return 1
  fi

  # Find the .app bundle inside the mounted volume
  local app_path
  app_path=$(find "$mount_point" -maxdepth 1 -name "*.app" -type d | head -1)
  if [[ -z "$app_path" ]]; then
    hdiutil detach "$mount_point" -quiet || true
    warn "No .app bundle found in DMG"
    return 1
  fi

  local app_name
  app_name=$(basename "$app_path")
  local dest="/Applications/${app_name}"
  local staged_dest="${dest}.new.$$"
  local previous_dest="${dest}.previous.$(date +%Y%m%d%H%M%S)"

  info "Installing ${app_name} to /Applications/..."
  [[ -d "$dest" ]] && info "Moving existing app bundle aside for deferred cleanup..."

  local SUDO
  SUDO=$(maybe_sudo)
  if [[ -w "/Applications" ]]; then
    rm -rf "${staged_dest:?}"
    cp -R "$app_path" "$staged_dest"
    if [[ -d "$dest" ]]; then
      mv "$dest" "$previous_dest"
    fi
    mv "$staged_dest" "$dest"
  else
    ensure_privileges
    ${SUDO} rm -rf "${staged_dest:?}"
    ${SUDO} cp -R "$app_path" "$staged_dest"
    if [[ -d "$dest" ]]; then
      ${SUDO} mv "$dest" "$previous_dest"
    fi
    ${SUDO} mv "$staged_dest" "$dest"
  fi

  info "Unmounting DMG..."
  hdiutil detach "$mount_point" -quiet || true

  # Create CLI symlink
  local cli_bin="${dest}/Contents/Resources/cli/ah-launcher"
  local symlink_dir="/usr/local/bin"

  if [[ -f "$cli_bin" ]]; then
    info "Creating CLI symlink..."
    if [[ ! -d "$symlink_dir" ]]; then
      if [[ -w "$(dirname "$symlink_dir")" ]]; then
        mkdir -p "$symlink_dir"
      else
        ensure_privileges
        ${SUDO} mkdir -p "$symlink_dir"
      fi
    fi

    if [[ -w "$symlink_dir" ]]; then
      ln -sf "$cli_bin" "${symlink_dir}/ah"
    else
      ensure_privileges
      ${SUDO} ln -sf "$cli_bin" "${symlink_dir}/ah"
    fi
    info "Symlinked ah to stable launcher at ${cli_bin}"
  else
    warn "CLI binary not found at ${cli_bin} — skipping symlink"
  fi

  info "Agent Harbor.app installed to /Applications/"

  # Activate the FSKit extension inside the app bundle. `ah system
  # enable-extensions` does it through the SystemExtensions framework; when it
  # cannot (an older app, or no approval yet), the manual steps follow.
  # (Carried over from the retired scripts/install.sh.)
  if [[ -x "$cli_bin" ]] && "$cli_bin" system enable-extensions >/dev/null 2>&1; then
    info "AgentHarborFS filesystem extension enabled"
    return 0
  fi

  # Print FSKit extension activation instructions
  echo ""
  info "To enable the AgentHarborFS filesystem extension:"
  info "  1. Open System Settings → General → Login Items & Extensions"
  info "  2. Click the ⓘ next to \"File System Extensions\""
  info "  3. Enable \"AgentHarborFSKitExtension\""
  echo ""

  # Offer to open System Settings
  if [[ -t 0 ]]; then
    printf '  Open System Settings now? [y/N] '
    read -r answer
    if [[ "$answer" =~ ^[Yy] ]]; then
      open "x-apple.systempreferences:com.apple.LoginItems-Settings.extension"
    fi
  fi
}

# ============================================================================
# Main installation dispatcher
# ============================================================================

# Install for this host, or stop before any change when it is not served.
install_native() {
  local family
  family="$(detect_os)"

  case "$family" in
  debian) run_install_plan "APT" "the Debian/Ubuntu package manager" plan_apt ;;
  fedora | rhel) run_install_plan "$(detect_package_manager "$family" | tr '[:lower:]' '[:upper:]')" "the Fedora/RHEL package manager" plan_rpm ;;
  alpine) run_install_plan "APK" "the Alpine Linux package manager" plan_apk ;;
  arch) run_install_plan "Pacman" "the Arch Linux package manager" plan_pacman ;;
  darwin) install_macos ;;
  suse)
    print_unsupported_routes "openSUSE and SLES are not supported: the .rpm packages depend on Fedora package names."
    ;;
  *)
    print_unsupported_routes "Unsupported distribution: $(describe_os)"
    ;;
  esac
}

# ============================================================================
# Internal installation function (can be called directly or used standalone)
# ============================================================================

# Run the native installation, then verify it. Returns 0 on success, 1 on
# failure; an unsupported host or a failed command exits.
run_native_install_internal() {
  local family
  family="$(detect_os)"

  info "Platform: $(detect_platform)"
  info "Distribution: $(describe_os) (${family})"
  info "Package: $PACKAGE"

  if ! install_native; then
    error "Native installation failed"
    return 1
  fi
  verify_installation "$family" || return 1
  note_missing_ripgrep "$family"
}

# >>> install-dev-only: the standalone entry point; the bundle's is install.sh's main.
main() {
  require_valid_version
  require_latest_version_on_linux
  require_supported_linux_arch
  check_existing_installation || return 0
  run_native_install_internal
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
# <<< install-dev-only
