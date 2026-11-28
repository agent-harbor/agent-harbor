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
  --version VERSION   macOS only: the version of the DMG to install (default: latest).
                      Linux installs the repository's current version; any value
                      but latest stops with exit status 2
  --dry-run           Print every command that would change the system, and change nothing
  --yes, -y           Skip confirmation prompts (same as --no-confirm)
  --no-confirm        Skip confirmation prompts (for automation)
  --verbose, -v       Enable verbose debug output
  -h, --help          Show this help message
  --native, --auto    Former installation methods; accepted, and change nothing

Environment Variables:
  VERSION             The same as --version (macOS only; default: latest)
  NO_CONFIRM          true: the same as --yes
  DRY_RUN             true: the same as --dry-run
  VERBOSE             true: the same as --verbose
  NO_COLOR            true: disable colored output

Without bash, the script installs it first on Alpine (apk add bash, confirmed
like any other change) and stops elsewhere, saying so.

Examples:
  # The route for this host, with confirmation
  curl -fsSL https://install.agent-harbor.com | sh

  # Show what would be done, change nothing
  curl -fsSL https://install.agent-harbor.com | sh -s -- --dry-run

  # No prompts (CI/automation)
  curl -fsSL https://install.agent-harbor.com | sh -s -- --yes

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
    # Retired (BPP-M2p): agent-harbor is accepted and changes nothing.
    --variant)
      refuse_retired_variant "--variant" "${2:-}"
      shift 2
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
    --verbose | -v)
      VERBOSE="true"
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      refuse_dropped_option "$1"
      die "Unknown option: $1"
      ;;
    esac
  done
}

# refuse_dropped_option OPTION: when OPTION is one of the aliases dropped on
# 2026-11-20 (operator decision, Zahary Karadjov; Q8 of the install-script
# draft), stop with exit status 2 before any change, saying what to use
# instead (specs/Packaging.md § Installation Method Selection). Any other
# option returns, and the caller reports it as unknown. They are not case
# labels of parse_args, so that every label there is an accepted option.
refuse_dropped_option() {
  local instead
  case "$1" in
  --full) instead="the installer always installs agent-harbor" ;;
  --cli-only) instead="the CLI is part of agent-harbor, which the installer installs" ;;
  --fs-only) instead="for filesystem mounts only, apt install agent-harbor-fs (or the host's package manager)" ;;
  --skip-verify) instead="the installer always verifies what it installs" ;;
  --no-color) instead="set NO_COLOR=true" ;;
  *) return 0 ;;
  esac
  error "$1 is no longer supported: ${instead}. Nothing was installed."
  exit 2
}

# refuse_retired_variant SPELLING VALUE: --variant (and PACKAGE_VARIANT) were
# retired when Agent Harbor became one package (operator decision 2026-11-21,
# Zahary Karadjov; specs/Packaging.md § Installation Method Selection).
# agent-harbor is accepted and changes nothing; any other value, or none,
# stops with exit status 2 before any change. SPELLING is how the user gave
# it: "--variant" or "PACKAGE_VARIANT=".
refuse_retired_variant() {
  local spelling="$1" value="$2" given extra=""
  [[ "$value" == "agent-harbor" ]] && return 0
  if [[ "$spelling" == "--variant" ]]; then given="--variant${value:+ ${value}}"; else given="${spelling}${value}"; fi
  [[ "$value" == "agent-harbor-fs" ]] &&
    extra=" To use the filesystem alone, install agent-harbor-fs with the package manager for filesystem mounts only."
  error "${given} is no longer supported: Agent Harbor is one package, agent-harbor, which this script installs.${extra} Nothing was installed."
  exit 2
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
  setup_colors
  [[ -z "${PACKAGE_VARIANT:-}" ]] || refuse_retired_variant "PACKAGE_VARIANT=" "$PACKAGE_VARIANT"

  # An Intel Mac has nothing to install: stop before the banner, the prompts
  # and any download. The backends also refuse it, but they run under `if`
  # (errexit is off there), so this gate is the one that stops the script
  # (PKG-AREQ4, specs/Packaging.md).
  require_apple_silicon_on_macos
  # The Linux repositories carry only the current release: a --version other
  # than latest stops here, before any command runs.
  require_valid_version
  require_latest_version_on_linux

  # NixOS: Agent Harbor comes from the fork's NixOS module, which sets up the
  # system services; the script changes nothing and prints its configuration.
  if [[ "$(detect_os)" == "nixos" ]]; then
    print_nixos_module_configuration
    refuse_retired_option
    return 0
  fi
  refuse_retired_option
  # Not x86_64: no repository carries this machine's packages.
  require_supported_linux_arch

  # An installed agent-harbor is offered the upgrade, or left as it is.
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
  info "Version: $VERSION | Package: $PACKAGE | Confirm: ${confirm_status}${dry_run_status}"

  if ! run_native_install_internal; then
    die "Native installation failed"
  fi

  if [[ "$DRY_RUN" == "true" ]]; then
    info "Dry run: nothing was changed"
  else
    print_completion_message "$(detect_os)"
  fi
}

# print_completion_message FAMILY: what to do next. On Linux, the agent-harbor
# package installs the snapshot daemon as a service whose
# socket admits the agent-harbor group, which the package creates empty; the
# steps are the ones the package's postinstall prints
# (packaging/nfpm/scripts/postinstall.sh). The step follows the init system
# the family's package ships the service for: the .deb, .rpm and Arch packages
# carry a socket-activated systemd pair, and the .apk an OpenRC service
# (packaging/openrc/ah-fs-snapshots-daemon), since Alpine runs OpenRC. Alpine
# has no gpasswd unless shadow is installed, so it joins the group with
# busybox addgroup.
print_completion_message() {
  local family="$1" n=1
  info ""
  if [[ "$family" == "darwin" ]]; then
    info "Agent Harbor installed. Run 'ah --help' to get started."
    return 0
  fi
  printf '%s\n' \
    "╭─────────────────────────────────────────╮" \
    "│  Agent Harbor installation complete! ✅  │" \
    "╰─────────────────────────────────────────╯" \
    "" \
    "Next steps:"
  if [[ "$family" == "alpine" ]]; then
    # shellcheck disable=SC2016 # $USER is for the user's shell to expand
    printf '%s\n' \
      "  ${n}. Let yourself use the snapshot daemon, and start it now and at boot:" \
      '     sudo addgroup "$USER" agent-harbor' \
      "     sudo rc-update add ah-fs-snapshots-daemon default" \
      "     sudo rc-service ah-fs-snapshots-daemon start" \
      ""
    print_snapshot_daemon_replacement_warning
  else
    # shellcheck disable=SC2016 # $USER is for the user's shell to expand
    printf '%s\n' \
      "  ${n}. Let yourself use the snapshot daemon, and enable its socket:" \
      '     sudo gpasswd -a "$USER" agent-harbor' \
      "     sudo systemctl enable --now ah-fs-snapshots-daemon.socket" \
      ""
  fi
  n=$((n + 1))
  printf '%s\n' \
    "  ${n}. Run onboarding wizard:" \
    "     ah onboard" \
    "" \
    "  $((n + 1)). Launch TUI dashboard:" \
    "     ah tui" \
    "" \
    "For help: ah --help"
}

# print_snapshot_daemon_replacement_warning: on Alpine, warn when the snapshot
# daemon still runs the old version after this install. The package's upgrade
# hook asked a running daemon to replace itself (rc-service
# ah-fs-snapshots-daemon upgrade), and a daemon whose live work holds the
# replacement, or whose replacement failed, keeps that state in
# /run/agentharborfsd/replacement-status.json, one line of compact JSON
# (specs/Daemon-Hot-Upgrades.md, "Under OpenRC: idle re-exec", "Deadline").
# The install itself succeeded, so the exit status stays 0. The file is mode
# 0640 root:agent-harbor; one this user cannot read (not yet in the group) is
# read through non-interactive sudo, and skipped when that needs a password.
# AH_SNAPSHOT_DAEMON_STATUS_FILE is a test seam
# (tests/install-script-native-routes-test).
print_snapshot_daemon_replacement_warning() {
  local file="${AH_SNAPSHOT_DAEMON_STATUS_FILE:-/run/agentharborfsd/replacement-status.json}"
  local status="" state version live_work
  [[ -e "$file" ]] || return 0
  if [[ -r "$file" ]]; then
    status="$(head -n 1 "$file" 2>/dev/null || true)"
  else
    status="$(sudo -n head -n 1 "$file" 2>/dev/null || true)"
  fi
  state="$(json_string_field state "$status")"
  version="$(json_string_field version "$status")"
  live_work="$(json_string_field live_work_text "$status")"
  case "$state" in
  pending | overdue)
    printf '%s\n' \
      "  ⚠ The snapshot daemon still runs its old version (${version:-unknown}):" \
      "     live work (${live_work:-not recorded}) holds its replacement, and it" \
      "     replaces itself with this version when that work ends." \
      "     To replace it now, which stops that work:" \
      "     sudo rc-service ah-fs-snapshots-daemon restart" \
      ""
    ;;
  failed)
    printf '%s\n' \
      "  ⚠ The snapshot daemon still runs its old version (${version:-unknown}):" \
      "     its last replacement failed (its log says why: idle_reexec_failed)." \
      "     To replace it now: sudo rc-service ah-fs-snapshots-daemon restart" \
      ""
    ;;
  esac
}

# json_string_field NAME TEXT: the value of the string field NAME in TEXT, one
# line of compact JSON whose values hold no escaped quotes; empty when absent.
json_string_field() {
  sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p" <<<"$2" | head -n 1
}

# Execute main with all arguments
main "$@"
