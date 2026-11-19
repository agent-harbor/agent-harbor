#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor Installation Script
#
# The one install script. scripts/bundle-install-script.sh bundles this file,
# install-nix.sh, install-native.sh and lib/common.sh into the single file
# served at https://install.agent-harbor.com, behind a POSIX sh entry; this
# file's usage, parse_args and main are the bundle's dispatcher.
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
# shellcheck source=install-nix.sh
source "${SCRIPT_DIR}/install-nix.sh"
# shellcheck source=install-native.sh
source "${SCRIPT_DIR}/install-native.sh"
# <<< install-dev-only

# ============================================================================
# Configuration
# ============================================================================

# Installation mode: "nix", "native", "auto", or empty (prompt on a terminal,
# else auto).
INSTALL_MODE="${INSTALL_MODE:-}"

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

Options:
  --native            Install with the system package manager (APT, DNF/YUM, APK, Pacman)
                      or, on macOS, from the DMG
  --nix               Install a Nix store path into the Nix profile
  --auto              Native packages when available, else Nix (the default without a terminal)
  --with-agents       Install AI coding agents without prompting (Nix only)
  --without-agents    Skip AI coding agent installation (Nix only)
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

Environment Variables:
  INSTALL_MODE        nix, native or auto (if not set: prompt on a terminal, else auto)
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
  curl -fsSL https://install.agent-harbor.com | sh -s -- --native --fs-only --yes

EOF
}

# parse_args ARGS...: set the install options from the command line.
parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --nix)
      INSTALL_MODE="nix"
      shift
      ;;
    --native)
      INSTALL_MODE="native"
      shift
      ;;
    --auto)
      INSTALL_MODE="auto"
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
    --with-agents)
      INSTALL_AGENTS="yes"
      shift
      ;;
    --without-agents)
      INSTALL_AGENTS="no"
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
# Backend selection logic
# ============================================================================

# prompt_install_method() is defined in lib/common.sh.

# Install via Nix (install-nix.sh). Returns 0 on success, 1 on failure.
try_nix_install() {
  if [[ "$DRY_RUN" == "true" ]]; then
    step "Dry run: the Nix route would install the embedded store path into the Nix profile"
    printf '%s\n' "${STORE_PATH_x86_64_linux:-<no store path embedded>} (x86_64-linux)" \
      "${STORE_PATH_aarch64_darwin:-<no store path embedded>} (aarch64-darwin)"
    return 0
  fi
  if ! run_nix_install_internal; then
    return 1
  fi
  info "Nix installation completed successfully"
  return 0
}

# Install via the native package manager (install-native.sh). Returns 0 on
# success, 1 on failure.
try_native_install() {
  info "Attempting native package installation..."
  if ! run_native_install_internal; then
    return 1
  fi
  [[ "$DRY_RUN" == "true" ]] || info "Native installation completed successfully"
  return 0
}

# Auto-detect: an existing Nix first, then native packages, then Nix.
# Sets INSTALL_MODE to the route that installed.
auto_install() {
  info "Auto-detecting best installation method..."

  # Ensure Nix is in PATH first (in case it was installed previously but PATH not set)
  ensure_nix_profile_in_path

  # 1. Existing Nix? Use it (developer fast path)
  if check_nix_installed; then
    info "Nix detected - using Nix install"
    if try_nix_install; then
      INSTALL_MODE="nix"
      return 0
    fi
    warn "Nix install failed, trying native..."
  else
    debug "Nix not found in PATH"
  fi

  # 2. Prefer native packages (no Nix needed for users)
  if try_native_install; then
    INSTALL_MODE="native"
    return 0
  fi

  # 3. Fallback to installing Nix
  warn "Native packages not available, will install via Nix"
  if try_nix_install; then
    INSTALL_MODE="nix"
    return 0
  fi

  die "Both installation methods failed"
}

# ============================================================================
# Main entry point
# ============================================================================

main() {
  parse_args "$@"
  setup_colors # --no-color is known only now
  require_known_variant

  # An Intel Mac has nothing to install: stop before the banner, the prompts
  # and any download. The backends also refuse it, but they run under `if`
  # (errexit is off there), so this gate is the one that stops the script
  # (PKG-AREQ4, specs/Packaging.md).
  require_apple_silicon_on_macos

  # An existing installation is left as it is.
  check_existing_installation || return 0

  print_banner

  # Enable shell tracing in verbose mode for maximum debugging
  if [[ "${VERBOSE:-false}" == "true" ]]; then
    debug "Verbose mode enabled - shell tracing active"
    set -x
  fi

  # No mode given: ask on a terminal, auto-detect without one (CI, piped).
  if [[ -z "$INSTALL_MODE" ]]; then
    if [[ "$NO_CONFIRM" != "true" && "$DRY_RUN" != "true" ]] && ! is_non_interactive; then
      if ! prompt_install_method; then
        die "Installation method selection failed"
      fi
    else
      INSTALL_MODE="auto"
    fi
  fi

  local confirm_status="yes" dry_run_status=""
  [[ "$NO_CONFIRM" == "true" ]] && confirm_status="no"
  [[ "$DRY_RUN" == "true" ]] && dry_run_status=" | Dry run"
  info "Mode: $INSTALL_MODE | Version: $VERSION | Variant: $PACKAGE_VARIANT | Confirm: ${confirm_status}${dry_run_status}"

  case "$INSTALL_MODE" in
  nix) try_nix_install || die "Nix installation failed" ;;
  native) try_native_install || die "Native installation failed" ;;
  auto) auto_install ;;
  *) die "Unknown install mode: $INSTALL_MODE" ;;
  esac

  if [[ "$INSTALL_MODE" == "nix" ]]; then
    if [[ "$DRY_RUN" != "true" ]]; then
      # Offer AI coding agent installation (Nix only)
      prompt_agent_install || true
      # A Nix profile may need a new shell before `ah` is on PATH.
      verify_installation || true
    fi
    return 0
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
