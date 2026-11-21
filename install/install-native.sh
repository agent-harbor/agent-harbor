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
#   PACKAGE_VARIANT=agent-harbor-fs DRY_RUN=true ./install-native.sh

set -euo pipefail

# >>> install-dev-only: the bundler (scripts/bundle-install-script.sh) drops
# this block, because the bundle already holds lib/common.sh.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"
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

# Testing options: SKIP_GPG_CHECK=true trusts the unsigned test repositories
# that CI's end-to-end run builds (scripts/build-test-repos.sh).
SKIP_GPG_CHECK="${SKIP_GPG_CHECK:-false}"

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

# APT (the Debian family).
plan_apt() {
  local options
  plan_prerequisites apt
  if [[ "$SKIP_GPG_CHECK" == "true" ]]; then
    options="[trusted=yes]"
  else
    as_root mkdir -p /etc/apt/keyrings
    fetch_into_root "${APT_REPO_URL}/gpg-key.asc" gpg --dearmor --yes -o /etc/apt/keyrings/agent-harbor.gpg
    options="[signed-by=/etc/apt/keyrings/agent-harbor.gpg]"
  fi
  write_root_file /etc/apt/sources.list.d/agent-harbor.list "deb ${options} ${APT_REPO_URL} stable main"
  as_root apt-get update
  as_root apt-get install -y "$PACKAGE_VARIANT" tmux
}

# DNF, or YUM where there is no DNF (the Fedora and RHEL families).
plan_rpm() {
  local pm gpg_check="1"
  pm="$(detect_package_manager rhel)"
  [[ "$SKIP_GPG_CHECK" == "true" ]] && gpg_check="0"
  plan_prerequisites "$pm"
  # The key first, then the repository that names it.
  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    as_root rpm --import "${YUM_REPO_URL}/gpg-key.asc"
  fi
  write_root_file /etc/yum.repos.d/agent-harbor.repo "[agent-harbor]
name=Agent Harbor Repository
baseurl=${YUM_REPO_URL}
enabled=1
gpgcheck=${gpg_check}
repo_gpgcheck=${gpg_check}
gpgkey=${YUM_REPO_URL}/gpg-key.asc
metadata_expire=1h
type=rpm-md"
  plan_replace_conflicting_variants "$pm"
  # `install` installs what is missing and leaves an installed package as it
  # is; `upgrade` then brings the variant to the repository's release.
  as_root "$pm" install -y "$PACKAGE_VARIANT" tmux
  as_root "$pm" upgrade -y "$PACKAGE_VARIANT"
}

# Pacman (the Arch family). The repository is laid out as
# ${ARCH_REPO_URL}/<arch>/agent-harbor.db (scripts/build-arch-repo.sh), so the
# Server line ends in /$arch; pacman expands $arch itself
# (https://man.archlinux.org/man/pacman.conf.5#REPOSITORY_SECTIONS).
plan_pacman() {
  local sig_level="Optional TrustAll"
  [[ "$SKIP_GPG_CHECK" == "true" ]] && sig_level="Never"
  plan_prerequisites pacman
  if ! grep -q '^\[agent-harbor\]' /etc/pacman.conf 2>/dev/null; then
    # shellcheck disable=SC2016 # $arch is pacman's variable, written literally
    write_root_file --append /etc/pacman.conf "
[agent-harbor]
SigLevel = ${sig_level}
Server = ${ARCH_REPO_URL}/"'$arch'
  fi
  # One full upgrade that also installs the variant: Arch does not support
  # partial upgrades
  # (https://wiki.archlinux.org/title/System_maintenance#Partial_upgrades_are_unsupported),
  # and this upgrades an installed variant with the rest of the system.
  plan_replace_conflicting_variants pacman
  as_root pacman -Syu --needed --noconfirm "$PACKAGE_VARIANT" tmux
}

# APK (Alpine). The repository is ${APK_REPO_URL}/<branch>/main and its index
# is signed with the RSA key published at ${APK_REPO_URL}/keys/ (apk verifies
# indexes with the keys in /etc/apk/keys, https://wiki.alpinelinux.org/wiki/Apk_spec).
plan_apk() {
  local repo_line="${APK_REPO_URL}/${APK_ALPINE_BRANCH}/main" untrusted=""
  plan_prerequisites apk
  if [[ "$SKIP_GPG_CHECK" == "true" ]]; then
    untrusted="--allow-untrusted"
  else
    as_root mkdir -p /etc/apk/keys
    fetch_into_root "${APK_REPO_URL}/keys/agent-harbor.rsa.pub" tee /etc/apk/keys/agent-harbor.rsa.pub
  fi
  if ! grep -qxF "$repo_line" /etc/apk/repositories 2>/dev/null; then
    write_root_file --append /etc/apk/repositories "$repo_line"
  fi
  as_root apk update ${untrusted:+"$untrusted"}
  plan_replace_conflicting_variants apk
  # --upgrade: an installed variant is upgraded, not left as it is.
  as_root apk add --upgrade ${untrusted:+"$untrusted"} "$PACKAGE_VARIANT" tmux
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
  info "Package variant: $PACKAGE_VARIANT"
  local conflicting
  conflicting="$(conflicting_variants "$(detect_package_manager "$family")")"
  if [[ -n "$conflicting" ]]; then
    info "${PACKAGE_VARIANT} replaces the installed ${conflicting}: the packages conflict, so only one is installed."
  fi

  if ! install_native; then
    error "Native installation failed"
    return 1
  fi
  verify_variant "$family"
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
