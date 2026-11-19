#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Common utilities for Agent Harbor installation scripts
# This library provides shared functions for platform detection,
# command checking, HTTP fetching, logging, and error handling.
#
# Usage:
#   source "$(dirname "$0")/lib/common.sh"

# Enable strict mode if not already enabled
set -euo pipefail

# ============================================================================
# Configuration
# ============================================================================

# Binary cache configuration (optional).
#
# There is no public Agent Harbor binary cache: the old Cachix cache was
# migrated to Attic and the public Attic buckets were then decommissioned
# (see agent-harbor-infra Public-Attic-Cache-Decommission). Installs fall back
# to cache.nixos.org + source builds by default. Set CACHIX_URL / CACHIX_KEY to
# opt into a private or self-hosted substituter.
CACHIX_URL="${CACHIX_URL:-}"
CACHIX_KEY="${CACHIX_KEY:-}"
NIXPKGS_KEY="${NIXPKGS_KEY:-cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=}"

# Allow disabling colors
NO_COLOR="${NO_COLOR:-false}"

# Install options shared by the dispatcher (install/install.sh, which sets them
# from its command line) and the backends. Each defaults from the environment.
VERSION="${VERSION:-latest}"
PACKAGE_VARIANT="${PACKAGE_VARIANT:-agent-harbor}"
NO_CONFIRM="${NO_CONFIRM:-false}"
# --dry-run: print every command that would change the system, change nothing.
DRY_RUN="${DRY_RUN:-false}"
SKIP_VERIFY="${SKIP_VERIFY:-false}"

# The package variants the repositories publish (packaging/nfpm/*.yaml).
# shellcheck disable=SC2034 # read by install/install.sh
PACKAGE_VARIANTS="agent-harbor agent-harbor-cli agent-harbor-fs"

# os-release(5) of the host. The tests point it at a fixture; nothing else
# should set it.
OS_RELEASE_FILE="${OS_RELEASE_FILE:-/etc/os-release}"

# ============================================================================
# Terminal colors
# ============================================================================

setup_colors() {
  if [[ "${NO_COLOR}" == "true" ]] || ! [[ -t 1 ]]; then
    RED=''
    GREEN=''
    YELLOW=''
    BLUE=''
    BOLD=''
    NC=''
  else
    RED='\033[0;31m'
    GREEN='\033[0;32m'
    YELLOW='\033[1;33m'
    BLUE='\033[0;34m'
    BOLD='\033[1m'
    NC='\033[0m'
  fi
}

# Initialize colors
setup_colors

# ============================================================================
# Logging functions
# ============================================================================

# Verbose mode flag - set to "true" to enable debug output
VERBOSE="${VERBOSE:-false}"

info() {
  printf "%b[INFO]%b %s\n" "${GREEN}" "${NC}" "$*" >&2
}

warn() {
  printf "%b[WARN]%b %s\n" "${YELLOW}" "${NC}" "$*" >&2
}

error() {
  printf "%b[ERROR]%b %s\n" "${RED}" "${NC}" "$*" >&2
}

die() {
  error "$*"
  exit 1
}

step() {
  printf "\n%b==>%b %b%s%b\n" "${BLUE}" "${NC}" "${BOLD}" "$*" "${NC}" >&2
}

# Debug logging - only prints when VERBOSE is "true"
debug() {
  if [[ "$VERBOSE" == "true" ]]; then
    printf "%b[DEBUG]%b %s\n" "${BLUE}" "${NC}" "$*" >&2
  fi
}

# ============================================================================
# Confirmation for dangerous commands
# ============================================================================

# Check if running in non-interactive mode (no terminal access)
# Returns 0 if non-interactive, 1 if interactive
is_non_interactive() {
  # If stdin is a TTY, we're definitely interactive
  if [[ -t 0 ]] && [[ -t 1 ]]; then
    return 1
  fi

  # Even with piped stdin (curl | sh), we might have a controlling terminal.
  # Open /dev/tty to find out: the device node exists and passes `-r` in every
  # process, but opening it fails (ENXIO) without a controlling terminal, as in
  # CI or a detached session (https://man7.org/linux/man-pages/man4/tty.4.html).
  if (exec </dev/tty) 2>/dev/null; then
    return 1
  fi

  # No TTY access at all - truly non-interactive
  return 0
}

# Confirm a dangerous action with the user
# Usage: confirm_danger <intent_description> <command_description> [default_answer]
#   intent_description: What we're trying to accomplish (e.g., "Install Nix package manager")
#   command_description: The actual command that will run (e.g., "curl ... | sh -s -- install")
#   default_answer: "y" or "n" (default: "y" if interactive, "n" if non-interactive)
# Returns: 0 if confirmed, 1 if declined
confirm_danger() {
  local intent="$1"
  local command="$2"
  local default_answer="${3:-}"

  # Auto-confirm if explicitly requested
  if [[ "${NO_CONFIRM:-false}" == "true" ]]; then
    return 0
  fi

  # Set default based on interactivity if not provided
  if [[ -z "$default_answer" ]]; then
    if is_non_interactive; then
      default_answer="n"
    else
      default_answer="y"
    fi
  fi

  printf "\n" >&2
  step "$intent"

  # Print the command in a visually distinct block
  printf "%b┃%b %s\n" "${BLUE}" "${NC}" "This will run the following command:" >&2
  printf "%b┃%b\n" "${BLUE}" "${NC}" >&2
  # Indent multi-line commands for readability
  echo "$command" | while IFS= read -r line; do
    printf "%b┃%b   %s\n" "${BLUE}" "${NC}" "$line" >&2
  done
  printf "%b┃%b\n" "${BLUE}" "${NC}" >&2

  # In non-interactive mode, use default answer
  if is_non_interactive; then
    if [[ "$default_answer" == "y" ]]; then
      info "Non-interactive mode: proceeding (default: yes)"
      return 0
    else
      warn "Non-interactive mode: skipping (default: no)"
      return 1
    fi
  fi

  # Interactive prompt
  local prompt_text
  if [[ "$default_answer" == "y" ]]; then
    prompt_text="[Y/n]"
  else
    prompt_text="[y/N]"
  fi

  printf "%b[CONFIRM]%b Do you want to proceed? %s " "${YELLOW}" "${NC}" "$prompt_text" >&2

  local response
  if ! read -r response </dev/tty 2>/dev/null; then
    # Failed to read from terminal (race condition or terminal detached)
    warn "Could not read from terminal, using default: $default_answer"
    if [[ "$default_answer" == "y" ]]; then
      return 0
    else
      return 1
    fi
  fi

  # Normalize response
  response=$(echo "$response" | tr '[:upper:]' '[:lower:]' | tr -d '[:space:]')

  if [[ -z "$response" ]]; then
    response="$default_answer"
  fi

  if [[ "$response" == "y" || "$response" == "yes" ]]; then
    return 0
  fi

  warn "User declined: $intent"
  return 1
}

# ============================================================================
# Command checking
# ============================================================================

# Check if a command exists
need_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    die "Required command not found: $1"
  fi
}

# Check if a command exists, return 0/1
has_cmd() {
  command -v "$1" >/dev/null 2>&1
}

# ============================================================================
# HTTP fetching
# ============================================================================

# Fetch a URL to stdout using curl or wget
# Usage: fetch <url> [extra_curl_args...]
fetch() {
  local url="$1"
  shift

  if has_cmd curl; then
    curl -fsSL "$@" "$url"
  elif has_cmd wget; then
    wget -q "$@" -O - "$url"
  else
    die "Neither curl nor wget is available. Please install one of them."
  fi
}

# Fetch a URL and save to file
# Usage: fetch_to <url> <output_file> [extra_curl_args...]
fetch_to() {
  local url="$1"
  local output="$2"
  shift 2

  if has_cmd curl; then
    curl -fsSL "$@" -o "$output" "$url"
  elif has_cmd wget; then
    wget -q "$@" -O "$output" "$url"
  else
    die "Neither curl nor wget is available. Please install one of them."
  fi
}

# ============================================================================
# Platform detection
# ============================================================================

# Agent Harbor for macOS is Apple Silicon (arm64) only: releases have carried
# no Intel macOS artifact since v0.4.0 (the `ort` crate has no
# x86_64-apple-darwin ONNX Runtime prebuilt), so no DMG, CLI tarball, Nix store
# path or cask exists for an Intel Mac (specs/Packaging.md, PKG-AREQ4).
INTEL_MACOS_MESSAGE="Agent Harbor for macOS supports Apple Silicon (arm64) only. This Mac is Intel (x86_64), and no Intel macOS build is published. Nothing was installed."

# The CPU of a macOS host, as `arm64`, `x86_64` or the raw `uname -m` value.
# A shell started under Rosetta 2 on an Apple Silicon Mac reports `x86_64` from
# `uname -m`, but the machine is arm64 and the arm64 build runs natively, so
# `hw.optional.arm64` (1 on Apple Silicon, absent on Intel) decides
# (https://developer.apple.com/documentation/apple-silicon/about-the-rosetta-translation-environment).
detect_macos_arch() {
  local machine
  machine="$(uname -m)"
  case "$machine" in
  arm64 | aarch64) echo "arm64" ;;
  x86_64 | amd64)
    if [[ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" == "1" ]]; then
      echo "arm64"
    else
      echo "x86_64"
    fi
    ;;
  *) echo "$machine" ;;
  esac
}

# Stop, before any download or Nix step, on an Intel Mac.
require_apple_silicon_on_macos() {
  [[ "$(uname -s)" == "Darwin" ]] || return 0
  if [[ "$(detect_macos_arch)" == "x86_64" ]]; then
    die "$INTEL_MACOS_MESSAGE"
  fi
  return 0
}

# Detect platform in nix format: x86_64-linux, aarch64-linux, aarch64-darwin.
detect_platform() {
  local arch os
  arch=$(uname -m)
  os=$(uname -s | tr '[:upper:]' '[:lower:]')

  case "$os" in
  linux)
    case "$arch" in
    x86_64 | amd64) echo "x86_64-linux" ;;
    aarch64 | arm64) echo "aarch64-linux" ;;
    *) die "Unsupported Linux architecture: $arch" ;;
    esac
    ;;
  darwin)
    case "$(detect_macos_arch)" in
    x86_64) die "$INTEL_MACOS_MESSAGE" ;;
    arm64) echo "aarch64-darwin" ;;
    *) die "Unsupported macOS architecture: $arch" ;;
    esac
    ;;
  *) die "Unsupported operating system: $os" ;;
  esac
}

# os_release_field NAME: print field NAME of $OS_RELEASE_FILE (empty if absent).
# The file is shell-compatible by definition (os-release(5)); it is sourced in
# a subshell so its VERSION, NAME, ... never clobber the installer's variables.
os_release_field() {
  [[ -r "$OS_RELEASE_FILE" ]] || return 0
  (
    # shellcheck source=/dev/null
    . "$OS_RELEASE_FILE" >/dev/null 2>&1
    eval "printf '%s' \"\${$1:-}\""
  )
}

# linux_family_of_word WORD: the distribution family an os-release ID (or one
# word of ID_LIKE) belongs to, or nothing.
linux_family_of_word() {
  case "$1" in
  debian | ubuntu | linuxmint | pop | elementary | zorin | raspbian | kali) echo "debian" ;;
  fedora) echo "fedora" ;;
  rhel | centos | rocky | almalinux | ol | amzn | scientific) echo "rhel" ;;
  arch | manjaro | endeavouros) echo "arch" ;;
  alpine) echo "alpine" ;;
  nixos) echo "nixos" ;;
  # openSUSE's IDs are opensuse-leap and opensuse-tumbleweed; ID_LIKE says suse.
  suse | sles | opensuse | opensuse-*) echo "suse" ;;
  esac
}

# Detect the host, as `darwin` or a Linux distribution family: debian, fedora,
# rhel, arch, alpine, nixos, suse, or `unknown`. A derivative distribution is
# found through its ID, then each word of ID_LIKE, then the first package
# manager on PATH, then the legacy /etc/*-release files (scripts/install.sh's
# rules, kept when it was retired).
detect_os() {
  if [[ "$(uname -s)" == "Darwin" ]]; then
    echo "darwin"
    return 0
  fi
  local word family
  for word in $(os_release_field ID) $(os_release_field ID_LIKE); do
    family="$(linux_family_of_word "$word")"
    if [[ -n "$family" ]]; then
      echo "$family"
      return 0
    fi
  done
  if has_cmd apt-get; then
    echo "debian"
  elif has_cmd dnf; then
    echo "fedora"
  elif has_cmd yum; then
    echo "rhel"
  elif has_cmd pacman; then
    echo "arch"
  elif has_cmd apk; then
    echo "alpine"
  elif [[ ! -r "$OS_RELEASE_FILE" && -f /etc/debian_version ]]; then
    echo "debian"
  elif [[ ! -r "$OS_RELEASE_FILE" && -f /etc/redhat-release ]]; then
    echo "rhel"
  elif [[ ! -r "$OS_RELEASE_FILE" && -f /etc/alpine-release ]]; then
    echo "alpine"
  else
    echo "unknown"
  fi
}

# The host's name for messages: PRETTY_NAME, else ID, else the kernel name.
describe_os() {
  local name
  name="$(os_release_field PRETTY_NAME)"
  [[ -n "$name" ]] || name="$(os_release_field ID)"
  [[ -n "$name" ]] || name="$(uname -s)"
  echo "$name"
}

# ============================================================================
# Privilege escalation
# ============================================================================

# Check if running as root
is_root() {
  [[ "$(id -u)" -eq 0 ]]
}

# Return "sudo" if not root, empty string if root
# Usage: $(maybe_sudo) command...
maybe_sudo() {
  if is_root; then
    echo ""
  else
    echo "sudo"
  fi
}

# Check if we have root privileges, set up sudo if needed
ensure_privileges() {
  if is_root; then
    # Already root
    return 0
  fi

  if ! has_cmd sudo; then
    die "This script requires root privileges, but sudo is not available."
  fi

  info "This script requires root privileges. You may be prompted for your password."

  # Validate sudo credentials
  if ! sudo -v >/dev/null 2>&1; then
    die "sudo authentication failed. Please ensure you have sudo access."
  fi
}

# ============================================================================
# Store paths (embedded at build time)
# ============================================================================

# Store paths for each platform, embedded directly in the install script.
# These are populated by `just generate-install-script` at build time.
# When empty, installation will fall back to an error message.
STORE_PATH_x86_64_linux="${STORE_PATH_x86_64_linux:-}"
STORE_PATH_aarch64_linux="${STORE_PATH_aarch64_linux:-}"
STORE_PATH_aarch64_darwin="${STORE_PATH_aarch64_darwin:-}"

# Agent bundle store paths (populated by `just generate-install-script`)
STORE_PATH_AGENTS_x86_64_linux="${STORE_PATH_AGENTS_x86_64_linux:-}"
STORE_PATH_AGENTS_aarch64_linux="${STORE_PATH_AGENTS_aarch64_linux:-}"
STORE_PATH_AGENTS_aarch64_darwin="${STORE_PATH_AGENTS_aarch64_darwin:-}"

# Get the embedded store path for the current platform
# Returns the store path on stdout, or returns 1 if not available
get_store_path() {
  local platform
  platform=$(detect_platform)

  local store_path=""
  case "$platform" in
  x86_64-linux) store_path="$STORE_PATH_x86_64_linux" ;;
  aarch64-linux) store_path="$STORE_PATH_aarch64_linux" ;;
  aarch64-darwin) store_path="$STORE_PATH_aarch64_darwin" ;;
  *) die "Unsupported platform: $platform" ;;
  esac

  if [[ -z "$store_path" ]]; then
    warn "No store path embedded for platform: $platform"
    warn "The install script may not have been built with store paths."
    warn "Run 'just generate-install-script' to regenerate."
    return 1
  fi

  info "Store path for $platform: $store_path"
  echo "$store_path"
}

# Get the embedded agent bundle store path for the current platform.
# Returns the store path on stdout, or returns 1 if not available.
get_agents_store_path() {
  local platform
  platform=$(detect_platform)

  local store_path=""
  case "$platform" in
  x86_64-linux) store_path="$STORE_PATH_AGENTS_x86_64_linux" ;;
  aarch64-linux) store_path="$STORE_PATH_AGENTS_aarch64_linux" ;;
  aarch64-darwin) store_path="$STORE_PATH_AGENTS_aarch64_darwin" ;;
  *) return 1 ;;
  esac

  if [[ -z "$store_path" ]]; then
    return 1
  fi

  debug "Agent bundle store path for $platform: $store_path"
  echo "$store_path"
}

# ============================================================================
# AI coding agent installation
# ============================================================================

# Agent installation mode: "yes", "no", or empty (prompt interactively)
INSTALL_AGENTS="${INSTALL_AGENTS:-}"

# Prompt user to install AI coding agents after the main CLI install.
# Only called for Nix-based installations. Skipped in non-interactive mode
# unless --with-agents is explicitly passed.
prompt_agent_install() {
  if [[ "$INSTALL_AGENTS" == "no" ]]; then
    info "Skipping agent installation (--without-agents)"
    return 0
  fi

  if [[ "$INSTALL_AGENTS" == "yes" ]]; then
    install_agents
    return $?
  fi

  # In non-interactive mode without explicit flag, skip
  if is_non_interactive; then
    info "Non-interactive mode: skipping agent installation"
    info "Use --with-agents to include AI coding agents"
    return 0
  fi

  printf "\n"
  step "AI Coding Agents"
  printf "\n"
  printf "Agent Harbor can install AI coding agents into your PATH.\n"
  printf "The following agents are included in the bundle:\n"
  printf "\n"
  printf "  • Claude Code           (Anthropic)\n"
  printf "  • Gemini CLI            (Google)\n"
  printf "  • OpenCode              (open source)\n"
  printf "  • Codex                 (OpenAI)\n"
  printf "  • Goose                 (Block)\n"
  printf "  • Amp                   (Sourcegraph)\n"
  printf "  • Qwen Code             (Alibaba)\n"
  printf "  • Cursor CLI            (Cursor)\n"
  printf "  • Windsurf              (Codeium)      [Linux x86_64 only]\n"
  printf "  • Copilot CLI, ccusage, crush, and more\n"
  printf "\n"
  printf "Install all AI coding agents? [Y/n]: "

  local response
  if ! read -r response </dev/tty 2>/dev/null; then
    debug "Could not read from terminal, skipping agent installation"
    return 0
  fi

  response=$(echo "$response" | tr '[:upper:]' '[:lower:]' | tr -d '[:space:]')

  case "$response" in
  "" | y | yes)
    install_agents
    ;;
  n | no)
    info "Skipping AI agent installation"
    info "You can install agents later with:"
    info "  nix profile add github:agent-harbor/agent-harbor#ah-agents"
    ;;
  *)
    warn "Invalid choice, skipping agent installation"
    info "You can install agents later with:"
    info "  nix profile add github:agent-harbor/agent-harbor#ah-agents"
    ;;
  esac
}

# Install AI coding agents from the embedded store path.
# Unlike the main CLI, there is no github flake fallback because the repo
# may be private. Agents are only available in bundled install scripts that
# have the store path pre-embedded.
install_agents() {
  info "Installing AI coding agents..."

  local agents_store_path=""
  agents_store_path=$(get_agents_store_path 2>/dev/null) || true

  if [[ -z "$agents_store_path" ]]; then
    warn "Agent bundle not available in this install script"
    info "You can install agents manually after the repo is public:"
    info "  nix profile add github:agent-harbor/agent-harbor#ah-agents"
    return 1
  fi

  if install_from_store_path "$agents_store_path"; then
    info "AI coding agents installed successfully! 🤖"
    return 0
  fi

  warn "Failed to install AI coding agents from binary cache"
  return 1
}

# ============================================================================
# Install plans: one list of commands, shown, confirmed, then run
# ============================================================================
#
# A backend describes its installation as a plan: a function that calls the
# step functions below (as_root, write_root_file, fetch_into_root) in order.
# The same function runs twice. With PLAN_MODE=print each step prints its
# command: that is the confirmation preview, and all that --dry-run does. With
# PLAN_MODE=exec each step runs it. What the user is shown is therefore exactly
# what runs, and --dry-run covers every backend without a second copy of it.
PLAN_MODE="exec"
# The privilege prefix of a plan's commands: "sudo", or empty when root.
SUDO=""

# Characters that need no quoting when a command is displayed.
DISPLAY_PLAIN_RE='^[A-Za-z0-9_./:=@%+,-]+$'

# display_command ARGS...: print a command as a shell would read it.
display_command() {
  local out="" arg q="'"
  for arg in "$@"; do
    if [[ "$arg" =~ $DISPLAY_PLAIN_RE ]]; then
      out="${out:+$out }${arg}"
    else
      out="${out:+$out }${q}${arg//$q/$q\\$q$q}${q}"
    fi
  done
  printf '%s\n' "$out"
}

# as_root CMD ARGS...: a plan step run with $SUDO. A failure stops the
# installer: later steps depend on it.
as_root() {
  if [[ "$PLAN_MODE" == "print" ]]; then
    display_command ${SUDO:+"$SUDO"} "$@"
    return 0
  fi
  # stdin is /dev/null: a plan step runs unattended (its confirmation came
  # before), and whatever stdin the installer has (the here-document of
  # install/posix-entry.sh, a caller's pipe) is not its input.
  if ! ${SUDO:+"$SUDO"} "$@" </dev/null; then
    die "Command failed: $(display_command ${SUDO:+"$SUDO"} "$@")"
  fi
}

# write_root_file [--append] PATH CONTENT: a plan step that writes (or
# appends) CONTENT and a newline to the root-owned file PATH.
write_root_file() {
  local append=""
  if [[ "$1" == "--append" ]]; then
    append="-a"
    shift
  fi
  local path="$1" content="$2"
  if [[ "$PLAN_MODE" == "print" ]]; then
    printf "%s <<'EOF'\n%s\nEOF\n" "$(display_command ${SUDO:+"$SUDO"} tee ${append:+"$append"} "$path")" "$content"
    return 0
  fi
  if ! printf '%s\n' "$content" | ${SUDO:+"$SUDO"} tee ${append:+"$append"} "$path" >/dev/null; then
    die "Could not write ${path}"
  fi
}

# fetch_into_root URL CMD ARGS...: a plan step that downloads URL and feeds it
# to CMD run with $SUDO (a key dearmored or written into a root-owned path).
fetch_into_root() {
  local url="$1"
  shift
  if [[ "$PLAN_MODE" == "print" ]]; then
    printf 'curl -fsSL %s | %s\n' "$url" "$(display_command ${SUDO:+"$SUDO"} "$@")"
    return 0
  fi
  if ! fetch "$url" | ${SUDO:+"$SUDO"} "$@" >/dev/null; then
    die "Could not fetch ${url} into: $(display_command "$@")"
  fi
}

# run_install_plan NAME DESCRIPTION PLAN: preview PLAN, then run it once the
# user confirms. Under --dry-run, print it and change nothing.
run_install_plan() {
  local name="$1" description="$2" plan="$3" preview
  SUDO="$(maybe_sudo)"
  if ! preview="$(PLAN_MODE=print "$plan")"; then
    die "Could not prepare the ${name} installation"
  fi
  if [[ "$DRY_RUN" == "true" ]]; then
    step "Dry run: the ${name} installation would run these commands"
    printf '%s\n' "$preview"
    return 0
  fi
  if ! confirm_package_manager_install "$name" "$description" "$preview"; then
    warn "${name} installation declined"
    return 1
  fi
  ensure_privileges
  PLAN_MODE="exec"
  "$plan"
}

# ============================================================================
# Package managers and prerequisites
# ============================================================================

# detect_package_manager FAMILY: apt, dnf, yum, pacman, apk, macos or unknown.
# The RHEL family uses dnf where it exists (RHEL 8 on) and yum before it.
detect_package_manager() {
  case "$1" in
  debian) echo "apt" ;;
  fedora | rhel)
    if has_cmd dnf; then echo "dnf"; else echo "yum"; fi
    ;;
  arch) echo "pacman" ;;
  alpine) echo "apk" ;;
  darwin) echo "macos" ;;
  *) echo "unknown" ;;
  esac
}

# package_installed PM PACKAGE: whether the package manager PM has PACKAGE
# installed. A read-only query.
package_installed() {
  case "$1" in
  apt) [[ "$(dpkg-query -W -f='${Status}' "$2" 2>/dev/null || true)" == *"install ok installed"* ]] ;;
  dnf | yum) rpm -q "$2" >/dev/null 2>&1 ;;
  pacman) pacman -Q "$2" >/dev/null 2>&1 ;;
  apk) apk info -e "$2" >/dev/null 2>&1 ;;
  *) return 1 ;;
  esac
}

# missing_prerequisites PM: the packages the installation needs that the host
# lacks, space-separated: curl when neither curl nor wget is present, gnupg for
# APT's key (unless SKIP_GPG_CHECK), and ca-certificates for HTTPS. Minimal
# container images (debian, ubuntu, rockylinux) lack some of them.
missing_prerequisites() {
  local pm="$1" missing=""
  if ! has_cmd curl && ! has_cmd wget; then
    missing="curl"
  fi
  if [[ "$pm" == "apt" && "${SKIP_GPG_CHECK:-false}" != "true" ]] && ! has_cmd gpg; then
    missing="${missing:+$missing }gnupg"
  fi
  if ! package_installed "$pm" ca-certificates; then
    missing="${missing:+$missing }ca-certificates"
  fi
  printf '%s' "$missing"
}

# ============================================================================
# Verification and unsupported hosts
# ============================================================================

# verify_commands FAMILY VARIANT: one command per line that proves the
# installed variant works. The macOS app bundle links only `ah` onto PATH.
verify_commands() {
  if [[ "$1" == "darwin" ]]; then
    echo "ah --version"
    return 0
  fi
  case "$2" in
  agent-harbor-fs) echo "agentharborfs-fuse --help" ;;
  *) printf '%s\n' "ah --version" "oq --version" ;;
  esac
}

# verify_variant FAMILY: run the variant's verify_commands; a failure fails the
# installation. --dry-run prints them, --skip-verify skips them.
verify_variant() {
  local family="$1" cmd
  if [[ "$SKIP_VERIFY" == "true" ]]; then
    info "Skipping verification (--skip-verify)"
    return 0
  fi
  if [[ "$DRY_RUN" == "true" ]]; then
    step "Dry run: verification would run"
    verify_commands "$family" "$PACKAGE_VARIANT"
    return 0
  fi
  step "Verifying ${PACKAGE_VARIANT}"
  # Each command's stdin is /dev/null, not the list this loop reads.
  while IFS= read -r cmd; do
    # shellcheck disable=SC2086 # each line is a command and its flag
    if ! $cmd </dev/null >/dev/null 2>&1; then
      error "Verification failed: '${cmd}' did not run."
      error "If it is not on PATH yet, start a new shell and run it again."
      return 1
    fi
    info "Verified: ${cmd}"
  done < <(verify_commands "$family" "$PACKAGE_VARIANT")
}

# print_unsupported_routes REASON: stop, before any change, on a host the
# native packages do not serve, and name the routes that do exist.
print_unsupported_routes() {
  error "$1"
  cat >&2 <<'EOF'
Nothing was installed. Agent Harbor is also available as:
  - the portable Linux tarball (x86_64, no root needed):
      https://downloads.agent-harbor.com/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz
  - the Docker image:
      docker pull ghcr.io/agent-harbor/agent-harbor
  - on NixOS, the services.agent-harbor module of https://github.com/agent-harbor/nixpkgs
Documentation: https://docs.agent-harbor.com/getting-started/installation
EOF
  exit 1
}

# ============================================================================
# Package manager confirmation helpers
# ============================================================================

# Confirm native package manager installation
# This provides a consistent confirmation experience across all package managers
# Usage: confirm_package_manager_install <pm_name> <pm_description> [commands...]
confirm_package_manager_install() {
  local pm_name="$1"
  local pm_description="$2"
  shift 2

  local intent="Install Agent Harbor via $pm_name
This will use $pm_description to install Agent Harbor and set up
our official repository for future updates."

  # Build command list from remaining arguments
  local commands=""
  for cmd in "$@"; do
    if [[ -n "$commands" ]]; then
      commands="$commands
$cmd"
    else
      commands="$cmd"
    fi
  done

  confirm_danger "$intent" "$commands" "y"
}

# ============================================================================
# Interactive installation method selection
# ============================================================================

# Return 0 when the current bundled installer represents a PR build.
is_pr_build_context() {
  if [[ "${BUILD_IS_PR:-}" == "true" ]] || [[ "${BUILD_IS_PR:-}" == "1" ]]; then
    return 0
  fi

  [[ -n "${BUILD_PR_URL:-}" ]]
}

# Display installation method comparison and prompt user for choice.
# Runs system checks first (OS detection, Nix availability, native package
# manager detection) and presents results alongside the options so the user
# can make an informed decision.
# Sets INSTALL_MODE to "nix" or "native" based on user input.
# Returns 0 on success, 1 if cannot prompt (non-interactive) or user cancels.
prompt_install_method() {
  # If we're in non-interactive mode without explicit choice, we can't prompt
  if is_non_interactive; then
    error "Cannot prompt for installation method in non-interactive mode."
    error "Please specify --nix or --native explicitly."
    error ""
    error "Example: curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --nix"
    return 1
  fi

  # ------------------------------------------------------------------
  # Run system checks upfront
  # ------------------------------------------------------------------
  local distro
  distro=$(detect_os)

  local nix_installed="no"
  ensure_nix_profile_in_path
  if check_nix_installed 2>/dev/null; then
    nix_installed="yes"
  fi

  local native_available="no"
  local pkg_manager="unknown"
  case "$distro" in
  debian | fedora | rhel | alpine | arch | darwin)
    native_available="yes"
    pkg_manager=$(detect_package_manager "$distro")
    ;;
  esac

  # ------------------------------------------------------------------
  # Display detected system information
  # ------------------------------------------------------------------
  printf "\n"
  step "Choose Installation Method"
  printf "\n"

  printf "%bSystem check results:%b\n" "${BOLD}" "${NC}"
  printf "  OS/distro detected: %b%s%b\n" "${BOLD}" "$distro" "${NC}"

  if [[ "$nix_installed" == "yes" ]]; then
    printf "  Nix package manager: %b✓ installed%b\n" "${GREEN}" "${NC}"
  else
    printf "  Nix package manager: %b✗ not installed%b (can be set up automatically)\n" "${YELLOW}" "${NC}"
  fi

  if [[ "$native_available" == "yes" ]]; then
    printf "  Native package manager: %b✓ %s%b\n" "${GREEN}" "$pkg_manager" "${NC}"
  else
    printf "  Native package manager: %b✗ unsupported distro%b\n" "${RED}" "${NC}"
  fi
  printf "\n"

  # ------------------------------------------------------------------
  # Check if this is a PR build where native packages are intentionally disabled.
  # Main/release installers still embed BUILD_COMMIT_SHA for provenance, so commit SHA
  # alone is not a reliable signal for gating native installation.
  # ------------------------------------------------------------------
  local is_pr_build="no"
  if is_pr_build_context; then
    is_pr_build="yes"
  fi

  # ------------------------------------------------------------------
  # Show option details
  # ------------------------------------------------------------------

  PRO="${GREEN}+${NC}"
  CON="${RED}-${NC}"

  printf "%b1) Nix Installation%b" "${BOLD}" "${NC}"
  if [[ "$nix_installed" == "yes" ]]; then
    printf "  %b★ Nix already installed — fast path!%b" "${GREEN}" "${NC}"
  fi
  printf "\n"
  printf "   ${PRO} %b\n" \
    "Fast binary cache install (seconds, not minutes)" \
    "Option to install AI coding agents (Claude Code, Goose, Gemini, OpenCode, Codex, Amp, etc.)" \
    "Node.js, npm, and all needed runtimes included" \
    "Can install/update/delete packages atomically and securely" \
    "Isolated in \`/nix\` — doesn't interfere with system"
  printf "   ${CON} %b\n" \
    "One-time Nix setup required (<1GB storage)" \
    "Newer ecosystem, may be unfamiliar"
  printf "\n"

  printf "%b2) Native Installation%b" "${BOLD}" "${NC}"
  if [[ "$is_pr_build" == "yes" ]]; then
    printf "  %b⚠ native packages are not available from arbitrary commits%b" "${RED}" "${NC}"
  elif [[ "$native_available" == "yes" ]]; then
    printf "  %b(via %s)%b" "${GREEN}" "$pkg_manager" "${NC}"
  else
    printf "  %b⚠ not available for %s%b" "${RED}" "$distro" "${NC}"
  fi
  printf "\n"
  printf "   ${PRO} %b\n" \
    "Uses system package manager (${pkg_manager})" \
    "No extra package manager needed" \
    "Familiar workflow for sysadmins" \
    "Integrates with system updates"
  printf "   ${CON} %b\n" \
    "AI agents NOT in distro repos — must install separately" \
    "Platform-specific, \`root\`/\`sudo\` often required"
  printf "\n"

  # ------------------------------------------------------------------
  # Determine default choice
  # ------------------------------------------------------------------
  local default_choice="1"

  if [[ "$is_pr_build" == "yes" ]]; then
    # Per-commit builds only have Nix packages available
    default_choice="1"
  elif [[ "$nix_installed" == "yes" ]]; then
    # Nix is already there — it's the obvious fast path
    default_choice="1"
  elif [[ "$native_available" == "no" ]]; then
    # Can't do native anyway
    default_choice="1"
  else
    # Both available, no Nix yet — default to native (no extra tooling)
    default_choice="2"
  fi

  local prompt_text="[1/2, default: ${default_choice}]"

  printf "Enter your choice %s: " "$prompt_text"

  local response
  if ! read -r response </dev/tty 2>/dev/null; then
    warn "Could not read from terminal, using default: $default_choice"
    response="$default_choice"
  fi

  # Normalize and validate response
  response=$(echo "$response" | tr -d '[:space:]')
  if [[ -z "$response" ]]; then
    response="$default_choice"
  fi

  case "$response" in
  1 | nix | Nix | NIX)
    INSTALL_MODE="nix"
    info "Selected: Nix installation"
    ;;
  2 | native | Native | NATIVE)
    if [[ "$is_pr_build" == "yes" ]]; then
      warn "Native installation is not available for per-commit builds"
      info "Native packages are only published for tagged releases"
      info "Falling back to Nix installation"
      INSTALL_MODE="nix"
    elif [[ "$native_available" != "yes" ]]; then
      warn "Native installation is not available for $distro"
      info "Falling back to Nix installation"
      INSTALL_MODE="nix"
    else
      INSTALL_MODE="native"
      info "Selected: Native installation"
    fi
    ;;
  *)
    warn "Invalid choice: $response"
    info "Please enter '1' for Nix or '2' for Native"
    return 1
    ;;
  esac

  printf "\n"
  return 0
}

# ============================================================================
# Nix installation helpers
# ============================================================================

# Check if Nix is already installed
check_nix_installed() {
  debug "Checking for 'nix' command..."
  has_cmd nix
}

# Ensure Nix profile directories are in PATH
# This is needed when running via "curl | bash" where the current shell
# doesn't inherit the user's normal shell environment with .nix-profile/bin
ensure_nix_profile_in_path() {
  # User profile (nix profile add installs here)
  if [[ -d "$HOME/.nix-profile/bin" ]] && [[ ":$PATH:" != *":$HOME/.nix-profile/bin:"* ]]; then
    export PATH="$HOME/.nix-profile/bin:$PATH"
  fi
  # System profile (daemon installs here)
  if [[ -d "/nix/var/nix/profiles/default/bin" ]] && [[ ":$PATH:" != *":/nix/var/nix/profiles/default/bin:"* ]]; then
    export PATH="/nix/var/nix/profiles/default/bin:$PATH"
  fi
}

# Check if Agent Harbor CLI is already installed
# Returns 0 if installed, 1 otherwise
is_ah_installed() {
  ensure_nix_profile_in_path
  command -v ah >/dev/null 2>&1
}

# Handle already-installed scenario
# Prints appropriate message and returns 0 (caller decides what to do)
handle_already_installed() {
  info "Agent Harbor CLI is already installed"
  ah --version
  info "Run 'ah --help' to get started, or reinstall to update"
  return 0
}

# Verify installation and print appropriate message
# Returns 0 if ah is found, 1 otherwise (but doesn't exit)
verify_installation() {
  # Ensure PATH is up to date before checking
  ensure_nix_profile_in_path

  # Detect if we can persist PATH changes:
  # - Sourced script: yes (runs in parent shell)
  # - Terminal stdin: no (script cannot modify parent environment)
  # - Pipe stdin: no (curl|bash, script cannot modify parent environment)
  local can_persist_path=false
  if [[ -t 0 ]] && [[ "${BASH_SOURCE[0]}" != "${0}" ]]; then
    # Interactive terminal AND sourced (source script.sh)
    can_persist_path=true
  fi

  if is_ah_installed; then
    info ""
    info "✅ Agent Harbor CLI installed!"
    ah --version

    # If PATH changes won't persist, advise user
    if [[ "$can_persist_path" != true ]]; then
      info ""
      info "Note: Run 'exec \$SHELL' to use 'ah' in this terminal"
      info "      (Scripts cannot modify parent shell environment)"
    fi
    return 0
  else
    warn "'ah' not immediately available in current shell"
    info ""
    info "Installation complete! 🎉"
    info "To use 'ah', start a new shell session or run: exec \$SHELL"
    return 1
  fi
}

# Unified entry point handler - checks if installed, returns 1 to signal "proceed with install"
# Usage: check_existing_installation || return 0
check_existing_installation() {
  ensure_nix_profile_in_path
  if is_ah_installed; then
    handle_already_installed
    return 1 # Signal to caller: don't proceed with installation
  fi
  return 0 # Proceed with installation
}

# Install Nix package manager
# Returns 0 on success, 1 on failure.
install_nix() {
  if check_nix_installed; then
    info "Nix already installed: $(nix --version)"
    return 0
  fi

  local os
  os=$(uname -s | tr '[:upper:]' '[:lower:]')

  # Build the command description based on platform
  local nix_installer_cmd
  local intent="Install Nix package manager"

  case "$os" in
  linux)
    nix_installer_cmd="curl -fsSL https://artifacts.nixos.org/nix-installer | sh -s -- install linux --no-confirm --init none"
    ;;
  darwin)
    nix_installer_cmd="curl -fsSL https://artifacts.nixos.org/nix-installer | sh -s -- install macos --no-confirm"
    ;;
  *)
    error "Unsupported platform for Nix installation: $os"
    return 1
    ;;
  esac

  # Add context about what Nix is
  local full_intent
  full_intent="$intent
This will install the Nix package manager from the official NixOS installer.
Nix is a powerful package manager that enables reproducible builds and
will allow Agent Harbor to be installed from our binary cache.
After installation, Nix will:
- Create /nix directory for storing packages
- Configure the Nix daemon and nixbld users for multi-user builds
- Add Cachix binary cache for faster Agent Harbor installs"

  # Confirm before installing Nix
  if ! confirm_danger "$full_intent" "$nix_installer_cmd" "y"; then
    warn "Nix installation declined by user"
    info "You can install Nix manually: https://nixos.org/download"
    return 1
  fi

  info "Installing Nix package manager..."

  case "$os" in
  linux)
    if ! fetch "https://artifacts.nixos.org/nix-installer" | sh -s -- install linux --no-confirm --init none; then
      error "Nix installer failed on Linux"
      return 1
    fi
    ;;
  darwin)
    if ! fetch "https://artifacts.nixos.org/nix-installer" | sh -s -- install macos --no-confirm; then
      error "Nix installer failed on macOS"
      return 1
    fi
    ;;
  esac

  # Source the Nix environment (Linux only)
  if [[ "$os" == "linux" ]]; then
    # shellcheck source=/dev/null
    if [[ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]]; then
      . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
    fi
  fi

  # Configure Nix
  mkdir -p ~/.config/nix

  if [[ -n "${GITHUB_TOKEN:-}" ]]; then
    echo "access-tokens = github.com=$GITHUB_TOKEN" >>~/.config/nix/nix.conf
  fi

  {
    echo "experimental-features = nix-command flakes"
    if [[ -n "$CACHIX_URL" ]]; then
      echo "extra-substituters = $CACHIX_URL"
      echo "extra-trusted-public-keys = $NIXPKGS_KEY $CACHIX_KEY"
    fi
    echo "narinfo-cache-negative-ttl = 0"
  } >>~/.config/nix/nix.conf

  info "Nix installed and configured"
}

# Install a package using nix profile (handles different nix versions)
nix_profile_install() {
  local target="$1"
  local extra_args=("${@:2}")

  # Try nix profile add first (preferred, non-deprecated)
  if nix profile add --help >/dev/null 2>&1; then
    debug "Using 'nix profile add'"
    nix profile add "$target" "${extra_args[@]}"
    return $?
  fi

  # Fall back to nix profile install (deprecated alias)
  if nix profile install --help >/dev/null 2>&1; then
    debug "Using 'nix profile install' (deprecated)"
    nix profile install "$target" "${extra_args[@]}"
    return $?
  fi

  # Fall back to nix-env (legacy)
  debug "Using 'nix-env -i' (legacy)"
  nix-env -i "$target"
}

# Track whether we've already offered the Nix trust self-heal during this run.
NIX_TRUST_PREFLIGHT_DONE="${NIX_TRUST_PREFLIGHT_DONE:-false}"

# Run a command with sudo when needed.
run_maybe_sudo() {
  if is_root; then
    "$@"
  else
    sudo "$@"
  fi
}

# Return 0 if current user appears in effective Nix trusted-users.
nix_current_user_is_trusted() {
  local current_user trusted_users token group_name
  current_user="$(id -un 2>/dev/null || true)"
  if [[ -z "$current_user" ]]; then
    return 1
  fi

  trusted_users="$(nix show-config trusted-users 2>/dev/null | sed -n 's/^trusted-users = //p' || true)"
  if [[ -z "$trusted_users" ]]; then
    return 1
  fi

  for token in $trusted_users; do
    case "$token" in
    "*")
      return 0
      ;;
    "$current_user")
      return 0
      ;;
    @*)
      group_name="${token#@}"
      if id -nG "$current_user" 2>/dev/null | tr ' ' '\n' | grep -Fxq "$group_name"; then
        return 0
      fi
      ;;
    esac
  done

  return 1
}

# Choose the system-level Nix config file to update.
nix_system_config_file() {
  if [[ -f /etc/nix/nix.custom.conf ]]; then
    echo "/etc/nix/nix.custom.conf"
    return 0
  fi

  echo "/etc/nix/nix.conf"
}

# Return 0 if a Nix config file already trusts the specified user.
nix_config_trusts_user() {
  local config_file="$1"
  local user_name="$2"

  # shellcheck disable=SC2016
  run_maybe_sudo awk -F '=' -v user_name="$user_name" '
    /^[[:space:]]*(trusted-users|extra-trusted-users)[[:space:]]*=/ {
      value = $2
      gsub(/^[[:space:]]+|[[:space:]]+$/, "", value)
      n = split(value, parts, /[[:space:]]+/)
      for (i = 1; i <= n; i++) {
        if (parts[i] == user_name) {
          found = 1
          exit
        }
      }
    }
    END { exit(found ? 0 : 1) }
  ' "$config_file"
}

# Restart the Nix daemon after system-level config changes.
restart_nix_daemon() {
  local os
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"

  case "$os" in
  darwin)
    run_maybe_sudo launchctl kickstart -k system/org.nixos.nix-daemon
    ;;
  linux)
    if has_cmd systemctl; then
      run_maybe_sudo systemctl restart nix-daemon || run_maybe_sudo systemctl restart nix-daemon.service
    elif has_cmd service; then
      run_maybe_sudo service nix-daemon restart
    else
      warn "Could not find a service manager to restart nix-daemon"
      return 1
    fi
    ;;
  *)
    warn "Unsupported platform for automatic nix-daemon restart: $os"
    return 1
    ;;
  esac
}

# Try to self-heal Nix trusted-user config and daemon restart.
configure_nix_trusted_user() {
  local current_user config_file attempt max_attempts
  current_user="$(id -un 2>/dev/null || true)"
  if [[ -z "$current_user" ]]; then
    warn "Could not determine current user for Nix trust configuration"
    return 1
  fi

  if ! ensure_privileges; then
    return 1
  fi

  config_file="$(nix_system_config_file)"
  info "Using Nix system config: $config_file"

  if ! run_maybe_sudo mkdir -p /etc/nix; then
    warn "Failed to create /etc/nix"
    return 1
  fi

  if ! run_maybe_sudo touch "$config_file"; then
    warn "Failed to create Nix config file: $config_file"
    return 1
  fi

  if nix_config_trusts_user "$config_file" "$current_user"; then
    info "Nix config already trusts '$current_user'"
  else
    if ! printf '\nextra-trusted-users = %s\n' "$current_user" | run_maybe_sudo tee -a "$config_file" >/dev/null; then
      warn "Failed to update Nix trusted users in $config_file"
      return 1
    fi
    info "Added '$current_user' to extra-trusted-users in $config_file"
  fi

  info "Restarting nix-daemon..."
  if ! restart_nix_daemon; then
    warn "Failed to restart nix-daemon automatically"
    return 1
  fi

  # launchd/systemd reload can be asynchronous on some hosts.
  # Poll briefly instead of using a single fixed sleep.
  max_attempts=10
  attempt=1
  while [[ $attempt -le $max_attempts ]]; do
    if nix_current_user_is_trusted; then
      info "Nix daemon now trusts '$current_user'"
      return 0
    fi
    sleep 1
    attempt=$((attempt + 1))
  done

  warn "Nix daemon trust check still failing after automatic configuration"
  return 1
}

# Offer an interactive self-heal when Nix daemon trust is missing.
maybe_offer_nix_trust_self_heal() {
  local current_user os restart_cmd prompt_cmd prompt_intent config_file

  if [[ "${NIX_TRUST_PREFLIGHT_DONE}" == "true" ]]; then
    return 0
  fi

  if ! check_nix_installed; then
    return 0
  fi
  if is_root; then
    return 0
  fi
  if nix_current_user_is_trusted; then
    return 0
  fi
  NIX_TRUST_PREFLIGHT_DONE="true"

  current_user="$(id -un 2>/dev/null || echo "<your-user>")"
  config_file="$(nix_system_config_file)"
  warn "Nix daemon does not trust user '$current_user'."
  warn "This can block Cachix and fail installation."

  if [[ "${NO_CONFIRM:-false}" == "true" ]]; then
    warn "Skipping automatic trust fix in --yes/--no-confirm mode."
    print_nix_untrusted_user_fix
    return 0
  fi

  # Only attempt interactive self-heal when we can reliably access /dev/tty.
  if ! [[ -t 1 ]] || ! (: </dev/tty) 2>/dev/null; then
    warn "Skipping automatic trust fix: no interactive terminal available."
    print_nix_untrusted_user_fix
    return 0
  fi

  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  case "$os" in
  darwin)
    restart_cmd="sudo launchctl kickstart -k system/org.nixos.nix-daemon"
    ;;
  linux)
    restart_cmd="sudo systemctl restart nix-daemon"
    ;;
  *)
    restart_cmd="# restart nix-daemon for your platform"
    ;;
  esac

  prompt_cmd="sudo sh -c 'echo \"extra-trusted-users = $current_user\" >> $config_file'
$restart_cmd"
  prompt_intent="Enable Nix trusted-user access for this installer run
This updates Nix daemon config to trust '$current_user' and restarts nix-daemon.
Without this, binary-cache installation can fail on this machine."

  if ! confirm_danger "$prompt_intent" "$prompt_cmd" "y"; then
    warn "Skipped automatic Nix trust configuration by user choice."
    return 0
  fi

  if ! configure_nix_trusted_user; then
    print_nix_untrusted_user_fix_warning
  fi

  return 0
}

# Install tmux for Nix installs when it's missing.
# Returns 0 on success, 1 on failure.
ensure_tmux_installed() {
  local tmux_store_path nix_err_file nix_output

  if has_cmd tmux; then
    info "tmux already installed"
    return 0
  fi

  info "Installing tmux terminal multiplexer..."
  nix_err_file="$(mktemp)"
  if ! tmux_store_path="$(
    nix build \
      --print-out-paths \
      --no-link \
      "nixpkgs#tmux" \
      --option extra-substituters "$CACHIX_URL" \
      --option trusted-public-keys "$NIXPKGS_KEY $CACHIX_KEY" \
      --option narinfo-cache-negative-ttl 0 \
      --extra-experimental-features "nix-command flakes" \
      2> >(tee "$nix_err_file" >&2)
  )"; then
    nix_output="$(cat "$nix_err_file")"
    rm -f "$nix_err_file"
    if nix_output_indicates_untrusted_user "$nix_output"; then
      print_nix_untrusted_user_fix
    fi
    warn "Failed to resolve tmux from nixpkgs"
    return 1
  fi
  rm -f "$nix_err_file"

  tmux_store_path="$(printf '%s\n' "$tmux_store_path" | tail -n1)"
  if [[ -z "$tmux_store_path" ]]; then
    warn "Could not determine tmux store path from nix build output"
    return 1
  fi

  if ! install_from_store_path "$tmux_store_path"; then
    warn "Failed to install tmux from store path"
    return 1
  fi

  if ! has_cmd tmux; then
    ensure_nix_profile_in_path
  fi
  if has_cmd tmux; then
    info "tmux installed successfully"
    return 0
  fi

  warn "tmux installation finished but command is not in PATH yet"
  return 1
}

# Detect Nix permission errors caused by untrusted users.
nix_output_indicates_untrusted_user() {
  local output="$1"

  case "$output" in
  *"restricted setting and you are not a trusted user"* | *"ignoring untrusted substituter"* | *"you are not a trusted user"*)
    return 0
    ;;
  *)
    return 1
    ;;
  esac
}

# Print remediation steps for non-trusted-user Nix daemon setups.
print_nix_untrusted_user_fix_inner() {
  local log_fn="${1:-error}"
  local current_user config_file
  current_user="$(id -un 2>/dev/null || echo "<your-user>")"
  config_file="$(nix_system_config_file)"

  "$log_fn" "Nix rejected Cachix cache settings because '$current_user' is not a trusted user."
  "$log_fn" "Fix this once, then rerun the installer:"
  "$log_fn" "  sudo sh -c 'echo \"extra-trusted-users = $current_user\" >> $config_file'"
  case "$(uname -s | tr '[:upper:]' '[:lower:]')" in
  darwin)
    "$log_fn" "  sudo launchctl kickstart -k system/org.nixos.nix-daemon"
    ;;
  linux)
    "$log_fn" "  sudo systemctl restart nix-daemon"
    ;;
  *)
    "$log_fn" "  Restart the Nix daemon for your platform"
    ;;
  esac
  "$log_fn" "If needed, adjust your Nix daemon config file manually before rerunning."
}

# Print hard remediation errors after an actual Nix command fails due to trust.
print_nix_untrusted_user_fix() {
  print_nix_untrusted_user_fix_inner error
}

# Print softer remediation guidance when preflight self-heal cannot be verified yet.
print_nix_untrusted_user_fix_warning() {
  warn "Nix trust self-heal could not be verified immediately after restarting nix-daemon."
  warn "Continuing installation. If a later Nix command reports an untrusted user, run:"
  print_nix_untrusted_user_fix_inner warn
}

# Install from a store path using nix-store -r + nix profile add
# Returns 0 on success, 1 on failure.
install_from_store_path() {
  local store_path="$1"
  local nix_err_file=""
  local nix_output=""

  info "Installing from store path: $store_path"
  debug "Cachix URL: $CACHIX_URL"

  # Fetch from binary cache
  debug "Fetching from binary cache with nix-store -r..."
  nix_err_file="$(mktemp)"
  if ! nix-store -r "$store_path" \
    --option extra-substituters "$CACHIX_URL" \
    --option trusted-public-keys "$NIXPKGS_KEY $CACHIX_KEY" \
    --option narinfo-cache-negative-ttl 0 2> >(tee "$nix_err_file" >&2); then
    nix_output="$(cat "$nix_err_file")"
    rm -f "$nix_err_file"
    if nix_output_indicates_untrusted_user "$nix_output"; then
      print_nix_untrusted_user_fix
    fi
    warn "Failed to fetch from binary cache"
    return 1
  fi
  rm -f "$nix_err_file"

  # Add to user profile
  nix_err_file="$(mktemp)"
  if ! nix_profile_install "$store_path" \
    --option extra-substituters "$CACHIX_URL" \
    --option trusted-public-keys "$NIXPKGS_KEY $CACHIX_KEY" 2> >(tee "$nix_err_file" >&2); then
    nix_output="$(cat "$nix_err_file")"
    rm -f "$nix_err_file"
    if nix_output_indicates_untrusted_user "$nix_output"; then
      print_nix_untrusted_user_fix
    fi
    warn "Profile install failed, binary available at: $store_path/bin"
    return 1
  fi
  rm -f "$nix_err_file"
}

# Install/refresh the systemd unit for ah-fs-snapshots-daemon when using
# non-package Linux installs (Nix profile/store-path). Native packages already
# ship this unit via package metadata.
setup_snapshot_daemon_systemd_unit_for_nix_profile() {
  local store_path="${1:-}"
  local os
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"

  if [[ "$os" != "linux" ]]; then
    return 0
  fi

  local daemon_bin=""
  if [[ -n "$store_path" ]] && [[ -x "$store_path/bin/ah-fs-snapshots-daemon" ]]; then
    daemon_bin="$store_path/bin/ah-fs-snapshots-daemon"
  elif has_cmd ah-fs-snapshots-daemon; then
    daemon_bin="$(command -v ah-fs-snapshots-daemon)"
  else
    warn "Skipping snapshot daemon systemd setup: ah-fs-snapshots-daemon not found"
    return 0
  fi

  # These two units restate packaging/systemd/ah-fs-snapshots-daemon.{socket,service}
  # (this installer runs standalone, without the repository).
  # scripts/check-snapshot-daemon-units.sh fails if they drift apart.
  local unit_dir="/etc/systemd/system"
  local tmp_dir
  if ! tmp_dir="$(mktemp -d)"; then
    warn "Skipping snapshot daemon systemd setup: failed to create temporary directory"
    return 0
  fi

  cat >"$tmp_dir/ah-fs-snapshots-daemon.socket" <<'EOF'
[Unit]
Description=Agent Harbor Filesystem Snapshots Daemon Socket
Documentation=https://github.com/agent-harbor/agent-harbor

[Socket]
ListenStream=/run/agentharborfsd/ah-fs-snapshots-daemon
SocketUser=root
SocketGroup=agent-harbor
SocketMode=0660
DirectoryMode=0750
RemoveOnStop=true

[Install]
WantedBy=sockets.target
EOF

  cat >"$tmp_dir/ah-fs-snapshots-daemon.service" <<EOF
[Unit]
Description=Agent Harbor Filesystem Snapshots Daemon
Documentation=https://github.com/agent-harbor/agent-harbor
Documentation=man:ah-fs-snapshots-daemon(1)
Requires=ah-fs-snapshots-daemon.socket
After=ah-fs-snapshots-daemon.socket local-fs.target
Wants=zfs.target

[Service]
Type=notify
ExecStart=$daemon_bin --socket-path /run/agentharborfsd/ah-fs-snapshots-daemon --idle-exit-after 10min
Restart=on-failure
RestartSec=5
TimeoutStopSec=30
PrivateMounts=no
NoNewPrivileges=no
LockPersonality=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
SystemCallArchitectures=native
RestrictAddressFamilies=AF_UNIX AF_LOCAL
StandardOutput=journal
StandardError=journal
SyslogIdentifier=ah-fs-snapshots-daemon

[Install]
Also=ah-fs-snapshots-daemon.socket
EOF

  if ! is_root; then
    if ! has_cmd sudo; then
      warn "Skipping snapshot daemon systemd setup: sudo is required"
      rm -rf "$tmp_dir"
      return 0
    fi
    if ! sudo -v >/dev/null 2>&1; then
      warn "Skipping snapshot daemon systemd setup: sudo authentication failed"
      rm -rf "$tmp_dir"
      return 0
    fi
  fi

  local unit
  for unit in ah-fs-snapshots-daemon.socket ah-fs-snapshots-daemon.service; do
    if ! $(maybe_sudo) mkdir -p "$unit_dir" ||
      ! $(maybe_sudo) cp "$tmp_dir/$unit" "$unit_dir/$unit" ||
      ! $(maybe_sudo) chmod 0644 "$unit_dir/$unit"; then
      warn "Failed to install snapshot daemon unit at $unit_dir/$unit"
      rm -rf "$tmp_dir"
      return 0
    fi
  done
  rm -rf "$tmp_dir"

  # Socket access is root-equivalent for snapshot operations; membership of
  # this group is the operator's decision, the installer only creates it.
  if ! getent group agent-harbor >/dev/null 2>&1; then
    $(maybe_sudo) groupadd -r agent-harbor || warn "Failed to create the agent-harbor group"
  fi

  info "Installed snapshot daemon systemd units in $unit_dir"
  info "Configured ExecStart=$daemon_bin"

  if has_cmd systemctl; then
    if ! $(maybe_sudo) systemctl daemon-reload; then
      warn "Failed to reload systemd daemon (unit files were still installed)"
    fi
    local prefix=""
    is_root || prefix="sudo "
    info "Allow trusted users with: ${prefix}gpasswd -a <user> agent-harbor"
    info "Enable the daemon with: ${prefix}systemctl enable --now ah-fs-snapshots-daemon.socket"
    info "Allow datasets with a drop-in for ah-fs-snapshots-daemon.service (see packaging/systemd)"
  else
    warn "systemctl not found; installed units but could not run daemon-reload"
  fi

  return 0
}

# Install ah-fs-snapshots-daemon as a LaunchDaemon on macOS.
# Uses the daemon's built-in `install` subcommand which handles plist creation,
# launchctl bootstrap, and socket verification.
# This function follows the same pattern as setup_snapshot_daemon_systemd_unit_for_nix_profile
# for Linux, leveraging existing sudo access from the install script.
setup_snapshot_daemon_launchd_for_macos() {
  local store_path="${1:-}"
  local os
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"

  if [[ "$os" != "darwin" ]]; then
    return 0
  fi

  local daemon_bin=""
  if [[ -n "$store_path" ]] && [[ -x "$store_path/bin/ah-fs-snapshots-daemon" ]]; then
    daemon_bin="$store_path/bin/ah-fs-snapshots-daemon"
  elif has_cmd ah-fs-snapshots-daemon; then
    daemon_bin="$(command -v ah-fs-snapshots-daemon)"
  else
    warn "Skipping snapshot daemon LaunchDaemon setup: ah-fs-snapshots-daemon not found"
    return 0
  fi

  info "Installing Agent Harbor daemon as LaunchDaemon..."

  # Use the daemon's built-in install subcommand
  # This handles plist creation, launchctl bootstrap, socket verification
  if is_root; then
    if "$daemon_bin" install; then
      info "✓ Daemon installed successfully"
      return 0
    else
      warn "Failed to install daemon. You can install manually later with:"
      warn "  sudo ah-fs-snapshots-daemon install"
      return 0
    fi
  else
    if ! has_cmd sudo; then
      warn "Skipping snapshot daemon LaunchDaemon setup: sudo is required"
      return 0
    fi
    if ! sudo -v >/dev/null 2>&1; then
      warn "Skipping snapshot daemon LaunchDaemon setup: sudo authentication failed"
      return 0
    fi
    if sudo "$daemon_bin" install; then
      info "✓ Daemon installed successfully"
      return 0
    else
      warn "Failed to install daemon. You can install manually later with:"
      warn "  sudo ah-fs-snapshots-daemon install"
      return 0
    fi
  fi
}

# Note: Git-based flake installation has been removed.
# The installer only supports binary cache installation via nix-store.
# This ensures fast, reproducible installs without requiring source builds.
# To install from source, clone the repository and build manually:
#   git clone https://github.com/agent-harbor/agent-harbor-public
#   cd agent-harbor && nix build .#ah
