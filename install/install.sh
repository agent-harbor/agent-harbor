#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor Installation Script
#
# The one install script. scripts/bundle-install-script.sh bundles this file,
# install-native.sh and lib/common.sh into the single file
# served at https://install.agent-harbor.com, behind a POSIX sh entry; this
# file's usage, parse_args and main are the bundle's dispatcher.
#
# The host decides the route: the native packages on Linux, the DMG on macOS,
# and on NixOS nothing is installed and the configuration of the
# agent-harbor/nixpkgs fork's NixOS module is printed. There is no Nix route:
# it never installed the system services Agent Harbor needs, and was retired
# (operator decision 2026-11-19; milestones/2026-11-19-Install-Script-and-Nix-Route,
# IS-M2).
#
# Usage:
#   curl -fsSL https://install.agent-harbor.com | sh
#   curl -fsSL https://install.agent-harbor.com | sh -s -- --dry-run
#   bash install/install.sh --native --dry-run       # from a checkout

set -euo pipefail

# >>> install-dev-only: the bundler (scripts/bundle-install-script.sh) drops
# this block, because the bundle already holds these files.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"
# shellcheck source=install-native.sh
source "${SCRIPT_DIR}/install-native.sh"
# <<< install-dev-only

# ============================================================================
# Configuration
# ============================================================================

# The retired Nix route's option the script was given (--nix, --with-agents,
# --without-agents or INSTALL_MODE=nix), or empty. main refuses it with exit
# status 2 before any change, naming the route this host takes.
RETIRED_OPTION=""

# ============================================================================
# Banner
# ============================================================================

print_banner() {
  printf "%b" "${BOLD}"
  printf "    _                    _     _   _            _               \n"
  printf "   / \\   __ _  ___ _ __ | |_  | | | | __ _ _ __| |__   ___  _ __ \n"
  printf "  / _ \\ / _\` |/ _ \\ '_ \\| __| | |_| |/ _\` | '__| '_ \\ / _ \\| '__|\n"
  printf " / ___ \\ (_| |  __/ | | | |_  |  _  | (_| | |  | |_) | (_) | |   \n"
  printf "/_/   \\_\\__, |\\___|_| |_|\\__| |_| |_|\\__,_|_|  |_.__/ \\___/|_|   \n"
  printf "        |___/                                                    \n"
  printf "%b" "${NC}"
  printf "\n"
  printf "Agent Harbor Installation Script\n"
  printf "https://agent-harbor.com\n"
  printf "\n"

  # Build provenance: set by the bundler (scripts/bundle-install-script.sh).
  if [[ -n "${BUILD_PR_URL:-}" ]]; then
    printf "* PR: %s\n" "$BUILD_PR_URL"
  fi
  if [[ -n "${BUILD_COMMIT_SHA:-}" ]]; then
    printf "* Commit: %s\n" "$BUILD_COMMIT_SHA"
  fi
  if [[ -n "${BUILD_PR_URL:-}${BUILD_COMMIT_SHA:-}" ]]; then
    printf "\n"
  fi

  printf "For installation options and troubleshooting, visit:\n"
  printf "https://docs.agent-harbor.com/getting-started/installation\n"
  printf "\n"
}

# ============================================================================
# Command line argument parsing
# ============================================================================

usage() {
  cat <<EOF
Agent Harbor Installation Script

Usage:
  curl -fsSL https://install.agent-harbor.com | sh
  curl -fsSL https://install.agent-harbor.com | sh -s -- [OPTIONS]

The host decides what is installed: on Linux the native packages, with the
system package manager (APT, DNF/YUM, APK, Pacman); on macOS the DMG. On NixOS
nothing is installed: the script prints how to enable the NixOS module of
https://github.com/agent-harbor/nixpkgs.

Options:
  --variant NAME      Package variant: agent-harbor (default), agent-harbor-cli, agent-harbor-fs
  --full, --cli-only, --fs-only
                      The same as --variant agent-harbor, agent-harbor-cli, agent-harbor-fs
  --version VERSION   Specific version to install (default: latest)
  --dry-run           Print every command that would change the system, and change nothing
  --yes, -y           Skip confirmation prompts (same as --no-confirm)
  --no-confirm        Skip confirmation prompts (for automation)
  --skip-verify       Do not run the installed commands afterwards
  --no-color          Disable colored output
  --verbose, -v       Enable verbose debug output
  -h, --help          Show this help message
  --native, --auto    Former installation methods; accepted, and change nothing

Environment Variables:
  VERSION             Version to install (default: latest)
  PACKAGE_VARIANT     Package variant (default: agent-harbor)
  NO_CONFIRM          true: the same as --yes
  DRY_RUN             true: the same as --dry-run
  SKIP_VERIFY         true: the same as --skip-verify
  VERBOSE             true: the same as --verbose
  NO_COLOR            true: the same as --no-color

Without bash, the script installs it first on Alpine (apk add bash, confirmed
like any other change) and stops elsewhere, saying so.

Examples:
  # The route for this host, with confirmation
  curl -fsSL https://install.agent-harbor.com | sh

  # Show what would be done, change nothing
  curl -fsSL https://install.agent-harbor.com | sh -s -- --dry-run

  # FUSE filesystem only, no prompts (CI/automation)
  curl -fsSL https://install.agent-harbor.com | sh -s -- --fs-only --yes

EOF
}

# parse_args ARGS...: set the install options from the command line.
parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
    # The former method names: the host decides the route now.
    --native | --auto)
      shift
      ;;
    # The retired Nix route's options, refused by main.
    --nix | --with-agents | --without-agents)
      RETIRED_OPTION="$1"
      shift
      ;;
    --variant)
      if [[ -n "${2:-}" ]]; then
        PACKAGE_VARIANT="$2"
        shift 2
      else
        die "--variant requires an argument"
      fi
      ;;
    --full)
      PACKAGE_VARIANT="agent-harbor"
      shift
      ;;
    --cli-only)
      PACKAGE_VARIANT="agent-harbor-cli"
      shift
      ;;
    --fs-only)
      PACKAGE_VARIANT="agent-harbor-fs"
      shift
      ;;
    --version)
      if [[ -n "${2:-}" ]]; then
        VERSION="$2"
        shift 2
      else
        die "--version requires an argument"
      fi
      ;;
    --dry-run)
      DRY_RUN="true"
      shift
      ;;
    --yes | -y)
      NO_CONFIRM="true"
      shift
      ;;
    --no-confirm)
      NO_CONFIRM="true"
      shift
      ;;
    --skip-verify)
      SKIP_VERIFY="true"
      shift
      ;;
    --no-color)
      NO_COLOR="true"
      shift
      ;;
    --verbose | -v)
      VERBOSE="true"
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      die "Unknown option: $1"
      ;;
    esac
  done
}

# Stop on a variant the repositories do not publish.
require_known_variant() {
  case " ${PACKAGE_VARIANTS} " in
  *" ${PACKAGE_VARIANT} "*) return 0 ;;
  esac
  die "Unknown package variant: ${PACKAGE_VARIANT} (one of: ${PACKAGE_VARIANTS})"
}

# ============================================================================
# Retired Nix route
# ============================================================================

# read_install_mode: take the retired INSTALL_MODE=nix from the environment.
# The former values native and auto are accepted and change nothing.
read_install_mode() {
  case "${INSTALL_MODE:-}" in
  "" | native | auto) ;;
  nix) [[ -n "$RETIRED_OPTION" ]] || RETIRED_OPTION="INSTALL_MODE=nix" ;;
  *) die "Unknown INSTALL_MODE: ${INSTALL_MODE}" ;;
  esac
}

# refuse_retired_option: when a retired option was given, stop with exit
# status 2, saying why and naming the route this host takes. On NixOS that
# route is the module configuration, printed before this is called.
refuse_retired_option() {
  [[ -n "$RETIRED_OPTION" ]] || return 0
  local family route
  family="$(detect_os)"
  error "${RETIRED_OPTION} is no longer supported: the installer's Nix route never installed the system services Agent Harbor needs, and was retired. Nothing was installed."
  if [[ "$family" == "nixos" ]]; then
    printf '%s\n' "On NixOS, Agent Harbor comes from the NixOS module configuration printed above." >&2
    exit 2
  fi
  if [[ "$family" == "darwin" ]]; then
    route="On macOS the installer installs the Agent Harbor DMG"
  else
    route="On $(describe_os) the installer installs the native packages, which bring the system services"
  fi
  printf '%s\n' "${route}; run the installer without ${RETIRED_OPTION}:" \
    "  curl -fsSL https://install.agent-harbor.com | sh" \
    "On NixOS, use the services.agent-harbor module of ${NIXPKGS_FORK_URL} instead." >&2
  exit 2
}

# ============================================================================
# Main entry point
# ============================================================================

main() {
  parse_args "$@"
  read_install_mode
  setup_colors # --no-color is known only now
  require_known_variant

  # An Intel Mac has nothing to install: stop before the banner, the prompts
  # and any download. The backends also refuse it, but they run under `if`
  # (errexit is off there), so this gate is the one that stops the script
  # (PKG-AREQ4, specs/Packaging.md).
  require_apple_silicon_on_macos

  # NixOS: Agent Harbor comes from the fork's NixOS module, which sets up the
  # system services; the script changes nothing and prints its configuration.
  if [[ "$(detect_os)" == "nixos" ]]; then
    print_nixos_module_configuration
    refuse_retired_option
    return 0
  fi
  refuse_retired_option

  # An existing installation is left as it is.
  check_existing_installation || return 0

  print_banner

  # Enable shell tracing in verbose mode for maximum debugging
  if [[ "${VERBOSE:-false}" == "true" ]]; then
    debug "Verbose mode enabled - shell tracing active"
    set -x
  fi

  local confirm_status="yes" dry_run_status=""
  [[ "$NO_CONFIRM" == "true" ]] && confirm_status="no"
  [[ "$DRY_RUN" == "true" ]] && dry_run_status=" | Dry run"
  info "Version: $VERSION | Variant: $PACKAGE_VARIANT | Confirm: ${confirm_status}${dry_run_status}"

  if ! run_native_install_internal; then
    die "Native installation failed"
  fi

  if [[ "$DRY_RUN" == "true" ]]; then
    info "Dry run: nothing was changed"
  else
    info ""
    if [[ "$PACKAGE_VARIANT" == "agent-harbor-fs" ]]; then
      info "Agent Harbor (${PACKAGE_VARIANT}) installed. Run 'agentharborfs-fuse --help' for its options."
    else
      info "Agent Harbor (${PACKAGE_VARIANT}) installed. Run 'ah --help' to get started."
    fi
  fi
}

# Execute main with all arguments
main "$@"
