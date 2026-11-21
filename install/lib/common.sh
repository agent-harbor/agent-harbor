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

# Allow disabling colors
NO_COLOR="${NO_COLOR:-false}"

# Install options shared by the dispatcher (install/install.sh, which sets them
# from its command line) and the backends. Each defaults from the environment.
VERSION="${VERSION:-latest}"
PACKAGE_VARIANT="${PACKAGE_VARIANT:-agent-harbor}"
NO_CONFIRM="${NO_CONFIRM:-false}"
# --dry-run: print every command that would change the system, change nothing.
DRY_RUN="${DRY_RUN:-false}"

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
#   intent_description: What we're trying to accomplish (e.g., "Install Agent Harbor via APT")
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

  if ask_yes_no "Do you want to proceed?" "$default_answer"; then
    return 0
  fi
  warn "User declined: $intent"
  return 1
}

# ask_yes_no QUESTION DEFAULT: ask QUESTION, with DEFAULT ("y" or "n") the
# answer to an empty reply, on the terminal; return 0 for yes. --yes
# (NO_CONFIRM) answers yes without asking. With no terminal to ask on, the
# answer is DEFAULT. The reply is read from /dev/tty, not stdin: under
# `curl | sh` stdin is the script itself.
ask_yes_no() {
  local question="$1" default="$2" prompt response
  if [[ "${NO_CONFIRM:-false}" == "true" ]]; then
    return 0
  fi
  if is_non_interactive; then
    [[ "$default" == "y" ]]
    return
  fi
  if [[ "$default" == "y" ]]; then prompt="[Y/n]"; else prompt="[y/N]"; fi
  printf "%b[CONFIRM]%b %s %s " "${YELLOW}" "${NC}" "$question" "$prompt" >&2
  if ! read -r response </dev/tty 2>/dev/null; then
    # The terminal went away between the check and the read.
    warn "Could not read from terminal, using default: $default"
    response="$default"
  fi
  response="$(printf '%s' "$response" | tr '[:upper:]' '[:lower:]' | tr -d '[:space:]')"
  [[ -n "$response" ]] || response="$default"
  [[ "$response" == "y" || "$response" == "yes" ]]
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

# Stop, before any download, on an Intel Mac.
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

# Agent Harbor's Linux packages are built for x86_64 only: the APT, YUM, Arch
# and Alpine repositories carry no other architecture (specs/Packaging.md,
# Public Release Channels, rows 4 to 7). Stop, before any change, on any other
# Linux machine, naming the routes that exist (draft §0 A14).
require_supported_linux_arch() {
  [[ "$(uname -s)" == "Linux" ]] || return 0
  local machine
  machine="$(uname -m)"
  case "$machine" in
  x86_64 | amd64) return 0 ;;
  esac
  print_unsupported_routes "Agent Harbor's Linux packages are built for x86_64 only, and this machine is ${machine}."
}

# require_valid_version: VERSION is `latest` or a release version (an optional
# v, then digits, dots, and an optional pre-release or build suffix of letters,
# digits, dots, + and -). It is put into the DMG URL on macOS and into messages,
# so anything else (a path, a URL, control characters) stops here with exit
# status 2, before any command runs, and is not echoed back.
require_valid_version() {
  [[ "$VERSION" == "latest" ]] && return 0
  [[ "$VERSION" =~ ^v?[0-9]+(\.[0-9]+)*([-+][0-9A-Za-z.+-]+)?$ ]] && return 0
  error "--version must be 'latest' or a release version such as 0.6.17. Nothing was installed."
  exit 2
}

# The Linux repositories carry only the current release, so on Linux only
# --version latest can be installed: any other value stops with exit status 2
# before any command runs (draft §0 A13). macOS installs the requested DMG.
require_latest_version_on_linux() {
  [[ "$(uname -s)" == "Linux" ]] || return 0
  [[ "$VERSION" == "latest" ]] && return 0
  error "--version ${VERSION} cannot be installed on Linux: Agent Harbor's package repositories carry only the current release, so the only version is 'latest'. Nothing was installed."
  exit 2
}

# os_release_field NAME: print field NAME of $OS_RELEASE_FILE (empty if absent).
# The file is shell-compatible by definition (os-release(5)); it is sourced in
# a subshell so its VERSION, NAME, ... never clobber the installer's variables.
os_release_field() {
  [[ -r "$OS_RELEASE_FILE" ]] || return 0
  (
    # shellcheck source=/dev/null
    . "$OS_RELEASE_FILE" >/dev/null 2>&1
    # Indirect expansion, not eval: NAME is only ever a variable name.
    [[ "$1" =~ ^[A-Z_][A-Z0-9_]*$ ]] || exit 0
    printf '%s' "${!1:-}"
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

# installed_package_version PM PACKAGE: print the installed version of
# PACKAGE, or nothing when the package manager does not say. A read-only
# query, used only in messages.
# shellcheck disable=SC2016 # ${Version} is dpkg-query's field, not a shell variable
installed_package_version() {
  local v=""
  case "$1" in
  apt) v="$(dpkg-query -W -f='${Version}' "$2" 2>/dev/null || true)" ;;
  dnf | yum) v="$(rpm -q --qf '%{VERSION}-%{RELEASE}' "$2" 2>/dev/null || true)" ;;
  # `pacman -Q PKG` prints "PKG VERSION".
  pacman) v="$(pacman -Q "$2" 2>/dev/null || true)" && v="${v#"$2" }" ;;
  # `apk info -e -v PKG` prints "PKG-VERSION".
  apk) v="$(apk info -e -v "$2" 2>/dev/null | head -n 1 || true)" && v="${v#"$2"-}" ;;
  esac
  # A version is one word; anything else (an error text) is not shown.
  if [[ "$v" =~ ^[A-Za-z0-9.:+~_-]+$ ]]; then
    printf '%s' "$v"
  fi
  return 0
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

# conflicting_variants PM: the installed packages that PACKAGE_VARIANT's
# package declares a conflict with, space-separated, so that the plan replaces
# them. agent-harbor and agent-harbor-cli conflict in every format; Arch's
# agent-harbor also conflicts with agent-harbor-fs, because pacman has no file
# takeover (packaging/nfpm/agent-harbor{,-cli}.yaml `overrides:`). APT needs
# no removal (the .debs also declare Replaces:, so `apt-get install -y`
# switches), but DNF, pacman --noconfirm and apk refuse the requested variant
# while one of these is installed. A read-only query.
conflicting_variants() {
  local pm="$1" candidates="" name found=""
  case "$PACKAGE_VARIANT" in
  agent-harbor)
    candidates="agent-harbor-cli"
    [[ "$pm" == "pacman" ]] && candidates="$candidates agent-harbor-fs"
    ;;
  agent-harbor-cli) candidates="agent-harbor" ;;
  esac
  [[ "$pm" == "apt" ]] && candidates=""
  for name in $candidates; do
    package_installed "$pm" "$name" && found="${found:+$found }$name"
  done
  printf '%s' "$found"
}

# plan_replace_conflicting_variants PM: the plan step that removes the
# installed variants the requested one conflicts with (conflicting_variants),
# run after the repository is set up and before the install. Nothing when
# there are none.
#   DNF/YUM: `swap`, which removes one package and installs the other in one
#     transaction (dnf(8), "Swap Command"; yum(8));
#   pacman: `-R --noconfirm` first: pacman's own "Remove <pkg>? [y/N]" for a
#     conflict defaults to no, which --noconfirm takes (pacman(8));
#   apk: `del` first: apk refuses to add a package that conflicts with an
#     installed one (apk-add(8)).
plan_replace_conflicting_variants() {
  local pm="$1" conflicting
  conflicting="$(conflicting_variants "$pm")"
  [[ -n "$conflicting" ]] || return 0
  # shellcheck disable=SC2086 # the package names are separate words
  case "$pm" in
  dnf | yum) as_root "$pm" swap -y $conflicting "$PACKAGE_VARIANT" ;;
  pacman) as_root pacman -R --noconfirm $conflicting ;;
  apk) as_root apk del $conflicting ;;
  esac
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
# installation. --dry-run prints them. Verification is never skipped: the
# former --skip-verify was dropped (operator decision 2026-11-20).
verify_variant() {
  local family="$1" cmd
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
  cat >&2 <<EOF
Nothing was installed. Agent Harbor is also available as:
  - the portable Linux tarball (x86_64, no root needed):
      https://downloads.agent-harbor.com/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz
  - the Docker image:
      docker pull ghcr.io/agent-harbor/agent-harbor
  - on NixOS, the services.agent-harbor module of ${NIXPKGS_FORK_URL}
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
# Existing installation
# ============================================================================

# check_existing_installation: when the selected variant is installed (on
# Linux its package, per variant; on macOS the app's `ah` on PATH), say so and
# offer the upgrade: "Agent Harbor <version> is installed. Upgrade? [y/N]"
# (draft §0 A11). --yes upgrades; with no terminal and no --yes, the
# installation is left as it is. Returns 0 to go on (nothing installed, the
# upgrade wanted, or --dry-run, which shows the upgrade plan), 1 to leave the
# installation as it is (the caller then exits 0).
# Usage: check_existing_installation || return 0
check_existing_installation() {
  local family pm version="" what
  family="$(detect_os)"
  if [[ "$family" == "darwin" ]]; then
    has_cmd ah || return 0
    version="$(ah --version </dev/null 2>/dev/null | head -n 1 || true)"
    version="${version#ah }"
    [[ "$version" =~ ^[A-Za-z0-9.:+~_-]+$ ]] || version=""
  else
    pm="$(detect_package_manager "$family")"
    package_installed "$pm" "$PACKAGE_VARIANT" || return 0
    version="$(installed_package_version "$pm" "$PACKAGE_VARIANT")"
  fi
  what="Agent Harbor${version:+ ${version}} is installed"
  info "Installed: ${PACKAGE_VARIANT}${version:+ ${version}}"
  if [[ "$DRY_RUN" == "true" ]]; then
    info "${what}; the commands below would upgrade it."
    return 0
  fi
  if [[ "$NO_CONFIRM" == "true" ]]; then
    info "${what}; upgrading it (--yes)."
    return 0
  fi
  if is_non_interactive; then
    info "${what}. Nothing was changed: there is no terminal to ask on. Run the installer with --yes to upgrade it."
    return 1
  fi
  if ask_yes_no "${what}. Upgrade?" n; then
    return 0
  fi
  info "${what}. Nothing was changed."
  return 1
}

# ============================================================================
# NixOS: the NixOS module of the agent-harbor/nixpkgs fork
# ============================================================================

# Agent Harbor's Nix packaging is the `agent-harbor` package and the NixOS
# module `services.agent-harbor` of this public fork
# (nixos/modules/services/misc/agent-harbor.nix). The module, not a profile
# install, sets up what Agent Harbor needs from the system: the
# socket-activated ah-fs-snapshots-daemon, its access group, installed-version
# activation and FUSE allow_other. So on NixOS the installer installs nothing
# and prints the module's configuration (operator decision 2026-11-19,
# Zahary Karadjov; the fork's README, section "Installing").
NIXPKGS_FORK_URL="https://github.com/agent-harbor/nixpkgs"

# url_exists URL: whether URL answers an anonymous HEAD request (redirects
# followed) with success. Neither curl nor wget: no.
url_exists() {
  if has_cmd curl; then
    curl -fsSIL --max-time 10 -o /dev/null "$1" >/dev/null 2>&1
  elif has_cmd wget; then
    wget -q --spider -T 10 "$1" >/dev/null 2>&1
  else
    return 1
  fi
}

# nixos_fork_branch: the fork's channel branch for this host's NixOS release,
# nixos-<VERSION_ID>-agent-harbor, when the fork has it; else
# nixos-unstable-agent-harbor. The fork keeps a branch only for the releases
# it serves (its README, "Channels"), so the branch is asked for by name.
nixos_fork_branch() {
  local release
  release="$(os_release_field VERSION_ID)"
  # A NixOS VERSION_ID is YY.MM; anything else is not put into a URL.
  if [[ "$release" =~ ^[0-9]+\.[0-9]+$ ]] &&
    url_exists "${NIXPKGS_FORK_URL}/tree/nixos-${release}-agent-harbor"; then
    echo "nixos-${release}-agent-harbor"
  else
    echo "nixos-unstable-agent-harbor"
  fi
}

# print_nixos_module_configuration: print, on stdout, how to install Agent
# Harbor on this NixOS host with the fork's module. Changes nothing.
print_nixos_module_configuration() {
  local branch user
  branch="$(nixos_fork_branch)"
  # The user who ran the script, also under sudo; the daemon socket's group
  # is granted to them.
  user="${SUDO_USER:-${USER:-}}"
  [[ -n "$user" ]] || user="$(id -un 2>/dev/null || true)"
  [[ -n "$user" ]] || user="<user>"
  cat <<EOF
Agent Harbor on NixOS comes from the NixOS module of the agent-harbor/nixpkgs fork.
This installer changes nothing on NixOS. In your flake:

  inputs.nixpkgs.url = "github:agent-harbor/nixpkgs/${branch}";

and in your NixOS configuration:

  nixpkgs.config.allowUnfree = true;   # the agent-harbor package is unfree
  services.agent-harbor.enable = true;
  services.agent-harbor.snapshotDaemon.allowedUsers = [ "${user}" ];

Then run: sudo nixos-rebuild switch
Branches and updates: ${NIXPKGS_FORK_URL}#installing
EOF
}
