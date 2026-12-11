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
NO_CONFIRM="${NO_CONFIRM:-false}"
# --dry-run: print every command that would change the system, change nothing.
DRY_RUN="${DRY_RUN:-false}"

# The one package the script installs: Agent Harbor is one package, the CLI
# core and the Electron app (operator decision 2026-11-21, BPP-M2p;
# specs/Packaging.md § Package Hierarchy). The former --variant is retired.
PACKAGE="agent-harbor"

# The package that owns the APT and YUM repositories' signing keys on a host,
# and the file it installs in each format (specs/Packaging.md § "The release
# key and its keyring package"). The install script bootstraps that file once
# from the repository root, then installs the package by name, which takes it
# over; the APT source and the .repo name the file, never a key.
KEYRING_PACKAGE="agent-harbor-archive-keyring"
APT_KEYRING_PATH="/usr/share/keyrings/agent-harbor-archive-keyring.pgp"
RPM_KEYRING_PATH="/etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor"
# The Arch and Alpine keyring packages, and the files whose owner step 6
# checks (§ "Signed Arch and Alpine repositories"). On Arch the install
# script adds the checked keys to pacman's own keyring (pacman verifies
# against nothing else); agent-harbor-keyring then keeps them current. On
# Alpine it writes each pinned key file to APK_KEYS_DIR while no package owns
# it, and agent-harbor-keys takes the identical file over.
PACMAN_KEYRING_PACKAGE="agent-harbor-keyring"
PACMAN_KEYRING_PATH="/usr/share/pacman/keyrings/agent-harbor.gpg"
APK_KEYS_PACKAGE="agent-harbor-keys"
APK_KEYS_DIR="/etc/apk/keys"

# The activated payload the packages' postinstall points at (specs/Packaging.md
# § Installed Version Activation Model). Overridden only by the tests, as the
# repository URLs are.
ACTIVATED_ROOT="${AH_ACTIVATED_ROOT:-/var/lib/agent-harbor/current}"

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
# step functions below (as_root, write_root_file and the bootstrap_* key
# steps) in order.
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

# keyring_fingerprints FILE: the primary-key fingerprints of the OpenPGP
# keyring FILE (binary or armoured), one per line. GnuPG reads it without
# importing it (`--show-keys`, GnuPG 2.2.8 and later) in a throwaway home, so
# the user's own keyring is neither read nor changed. In `--with-colons`
# output each `pub` record is followed by its `fpr` record
# (https://github.com/gpg/gnupg/blob/master/doc/DETAILS); subkeys (`sub`) are
# part of their primary key and are not listed. Fails when gpg cannot read
# the file.
keyring_fingerprints() {
  local file="$1" home listing status=0
  home="$(mktemp -d)"
  listing="$(GNUPGHOME="$home" gpg --batch --no-tty --with-colons --show-keys "$file" 2>/dev/null)" || status=$?
  rm -rf "${home:?}"
  [[ "$status" -eq 0 ]] || return 1
  printf '%s\n' "$listing" | awk -F: '$1 == "pub" { want = 1; next } want && $1 == "fpr" { print $10; want = 0 }'
}

# keyring_owner PM PATH: print the package that owns PATH, or nothing (and
# fail) when no package does. dpkg-query -S prints "<package>: <path>"
# (dpkg-query(1)); rpm -qf exits 1 for a file no package owns, and for one
# that does not exist; so do `pacman -Qqo` (pacman(8), which prints the name
# alone with -q) and `apk info -q --who-owns` (apk-info(8), the name alone
# with -q, in apk 2 and apk 3).
keyring_owner() {
  local pm="$1" path="$2" owner
  case "$pm" in
  apt)
    owner="$(dpkg-query -S "$path" 2>/dev/null)" || return 1
    owner="${owner%%:*}"
    ;;
  dnf | yum) owner="$(rpm -qf --queryformat '%{NAME}\n' "$path" 2>/dev/null)" || return 1 ;;
  pacman) owner="$(pacman -Qqo "$path" 2>/dev/null)" || return 1 ;;
  apk) owner="$(apk info -q --who-owns "$path" 2>/dev/null)" || return 1 ;;
  *) return 1 ;;
  esac
  [[ -n "$owner" ]] || return 1
  printf '%s\n' "$owner"
}

# fetch_checked_keyring URL FILE: download the OpenPGP keyring the repository
# serves at URL to FILE, and refuse it unless it holds at least one key and
# every key in it is one this installer pins (ARCHIVE_KEYRING_FINGERPRINTS,
# generated from packaging/keys/ when the installer is bundled). Prints the
# keyring's fingerprints. A refusal dies: nothing has been written by then.
fetch_checked_keyring() {
  local url="$1" file="$2" fingerprints fingerprint untrusted="" count=0
  [[ -n "${ARCHIVE_KEYRING_FINGERPRINTS:-}" ]] || die "This installer pins no repository key, so it cannot check ${url}."
  fetch_to "$url" "$file" || die "Could not download the repository keyring ${url}"
  fingerprints="$(keyring_fingerprints "$file")" || die "Could not read the repository keyring ${url} with gpg"
  for fingerprint in $fingerprints; do
    count=$((count + 1))
    case " ${ARCHIVE_KEYRING_FINGERPRINTS} " in
    *" ${fingerprint} "*) ;;
    *) untrusted="${untrusted:+$untrusted }${fingerprint}" ;;
    esac
  done
  if [[ "$count" -eq 0 || -n "$untrusted" ]]; then
    die "Refusing the repository keyring ${url}: it holds ${untrusted:-no key}, which this installer does not trust (trusted: ${ARCHIVE_KEYRING_FINGERPRINTS}). Nothing was installed."
  fi
  printf '%s\n' "$fingerprints"
}

# bootstrap_keyring PM URL PATH: a plan step that brings the repository's
# keys onto the host the first time (metacraft-dev-guidelines
# policies/package-repository-keys.md rule 7). It downloads the keyring the
# repository serves at URL and refuses it, before anything is written, unless
# every key in it is one this installer pins (ARCHIVE_KEYRING_FINGERPRINTS,
# generated from packaging/keys/ when the installer is bundled). It then
# writes the keyring to PATH, the file the keyring package installs, but only
# while no package owns PATH: a re-run never writes through the package's
# file. There is no fallback: a keyring that cannot be read or checked stops
# the installation.
bootstrap_keyring() {
  local pm="$1" url="$2" path="$3" tmp owner
  if [[ "$PLAN_MODE" == "print" ]]; then
    printf 'curl -fsSL %s -o <keyring>  # refused unless each key is one of: %s\n' "$url" \
      "${ARCHIVE_KEYRING_FINGERPRINTS:-<none pinned>}"
    printf '%s  # only while no package owns %s\n' \
      "$(display_command ${SUDO:+"$SUDO"} install -D -m 0644 '<keyring>' "$path")" "$path"
    return 0
  fi
  tmp="$(mktemp -d)"
  # The check dies in a subshell, so the temporary directory is removed here.
  if ! (fetch_checked_keyring "$url" "${tmp}/keyring" >/dev/null); then
    rm -rf "${tmp:?}"
    exit 1
  fi
  if owner="$(keyring_owner "$pm" "$path")"; then
    info "${path} belongs to the package ${owner}; it is not rewritten"
  elif ! ${SUDO:+"$SUDO"} install -D -m 0644 "${tmp}/keyring" "$path" </dev/null; then
    rm -rf "${tmp:?}"
    die "Could not write ${path}"
  fi
  rm -rf "${tmp:?}"
}

# bootstrap_pacman_keyring URL: a plan step that brings the Arch
# repository's keys into pacman's keyring the first time (guideline § 4.1,
# rule 5; the Arch wiki's procedure for an unofficial key, with the full
# fingerprints pinned). It downloads the armoured keyring at URL and refuses
# it, before anything is written, unless every key in it is pinned
# (fetch_checked_keyring). Then:
#   - `pacman-key --init`, which creates pacman's local signing key only when
#     the keyring has none (pacman-key's initialize(); a fresh container
#     image ships without one) and is otherwise a no-op;
#   - `pacman-key --add` of the checked file;
#   - `pacman-key --lsign-key` of each of its keys, every one of them pinned.
# agent-harbor-keyring, installed by name in the same plan, keeps the keys
# current from then on (its scriptlet runs `pacman-key --populate`).
bootstrap_pacman_keyring() {
  local url="$1" tmp fingerprints fingerprint
  if [[ "$PLAN_MODE" == "print" ]]; then
    printf 'curl -fsSL %s -o <keyring>  # refused unless each key is one of: %s\n' "$url" \
      "${ARCHIVE_KEYRING_FINGERPRINTS:-<none pinned>}"
    printf '%s  # creates pacman'"'"'s local signing key only if it has none\n' \
      "$(display_command ${SUDO:+"$SUDO"} pacman-key --init)"
    display_command ${SUDO:+"$SUDO"} pacman-key --add '<keyring>'
    for fingerprint in ${ARCHIVE_KEYRING_FINGERPRINTS:-<pinned-fingerprint>}; do
      printf '%s  # each key of <keyring>, every one pinned\n' \
        "$(display_command ${SUDO:+"$SUDO"} pacman-key --lsign-key "$fingerprint")"
    done
    return 0
  fi
  tmp="$(mktemp -d)"
  if ! fingerprints="$(fetch_checked_keyring "$url" "${tmp}/keyring")"; then
    rm -rf "${tmp:?}"
    exit 1
  fi
  as_root pacman-key --init
  as_root pacman-key --add "${tmp}/keyring"
  for fingerprint in $fingerprints; do
    as_root pacman-key --lsign-key "$fingerprint"
  done
  rm -rf "${tmp:?}"
}

# file_sha256 FILE: the SHA-256 of FILE in lower-case hex (sha256sum is in
# coreutils and in busybox, so on every Alpine host).
file_sha256() {
  local sum
  sum="$(sha256sum "$1")" || return 1
  printf '%s\n' "${sum%% *}"
}

# require_apk_key_pins: stop, before any change, when this installer pins no
# Alpine repository key. The bundle pins the keys of packaging/keys/apk/, and
# until the production key is minted that directory holds none: the APK route
# then refuses instead of installing from a repository it cannot check
# (specs/Packaging.md § "Signed Arch and Alpine repositories").
require_apk_key_pins() {
  [[ -n "${APK_KEY_PINS:-}" ]] ||
    die "This installer pins no Alpine repository key, so it cannot check ${APK_REPO_URL}. No signed Alpine repository is published yet; nothing was changed. Use the portable tarball meanwhile: https://downloads.agent-harbor.com/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz"
}

# bootstrap_apk_keys: a plan step that brings the Alpine repository's keys
# onto the host the first time (guideline § 4.2, rule 3). For each pinned
# key (APK_KEY_PINS, `<keyname>.rsa.pub=<sha256>` words, generated from
# packaging/keys/apk/ when the installer is bundled) it downloads
# ${APK_REPO_URL}/keys/<keyname>.rsa.pub and refuses it unless its SHA-256 is
# the pinned one; all are checked before any is written. It then writes each
# to /etc/apk/keys/ under the same name, byte for byte, but only while no
# package owns that path (`apk info --who-owns`), so a re-run never writes
# through agent-harbor-keys' file.
bootstrap_apk_keys() {
  local pin name sum tmp actual owner
  require_apk_key_pins
  if [[ "$PLAN_MODE" == "print" ]]; then
    for pin in $APK_KEY_PINS; do
      name="${pin%%=*}"
      sum="${pin#*=}"
      printf 'curl -fsSL %s/keys/%s -o <key>  # refused unless its SHA-256 is %s\n' "$APK_REPO_URL" "$name" "$sum"
      printf '%s  # only while no package owns %s/%s\n' \
        "$(display_command ${SUDO:+"$SUDO"} install -D -m 0644 '<key>' "${APK_KEYS_DIR}/${name}")" "$APK_KEYS_DIR" "$name"
    done
    return 0
  fi
  tmp="$(mktemp -d)"
  for pin in $APK_KEY_PINS; do
    name="${pin%%=*}"
    sum="${pin#*=}"
    if ! fetch_to "${APK_REPO_URL}/keys/${name}" "${tmp}/${name}"; then
      rm -rf "${tmp:?}"
      die "Could not download the repository key ${APK_REPO_URL}/keys/${name}"
    fi
    actual="$(file_sha256 "${tmp}/${name}")" || actual=""
    if [[ "$actual" != "$sum" ]]; then
      rm -rf "${tmp:?}"
      die "Refusing the repository key ${APK_REPO_URL}/keys/${name}: its SHA-256 is ${actual:-unreadable}, not the pinned ${sum}. Nothing was installed."
    fi
  done
  for pin in $APK_KEY_PINS; do
    name="${pin%%=*}"
    if owner="$(keyring_owner apk "${APK_KEYS_DIR}/${name}")"; then
      info "${APK_KEYS_DIR}/${name} belongs to the package ${owner}; it is not rewritten"
    elif ! ${SUDO:+"$SUDO"} install -D -m 0644 "${tmp}/${name}" "${APK_KEYS_DIR}/${name}" </dev/null; then
      rm -rf "${tmp:?}"
      die "Could not write ${APK_KEYS_DIR}/${name}"
    fi
  done
  rm -rf "${tmp:?}"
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
# lacks, space-separated: curl when neither curl nor wget is present, gpg to
# check the repository keyring's fingerprints on APT and DNF/YUM hosts (gnupg,
# or gnupg2 on the RPM distributions), and ca-certificates for HTTPS. Minimal
# container images (debian, ubuntu, rockylinux) lack some of them. pacman
# itself depends on gnupg, and the APK route checks a SHA-256 with busybox's
# sha256sum, so neither needs gpg installed.
missing_prerequisites() {
  local pm="$1" missing=""
  if ! has_cmd curl && ! has_cmd wget; then
    missing="curl"
  fi
  if ! has_cmd gpg; then
    case "$pm" in
    apt) missing="${missing:+$missing }gnupg" ;;
    dnf | yum) missing="${missing:+$missing }gnupg2" ;;
    esac
  fi
  if ! package_installed "$pm" ca-certificates; then
    missing="${missing:+$missing }ca-certificates"
  fi
  printf '%s' "$missing"
}

# ============================================================================
# Verification and unsupported hosts
# ============================================================================

# verify_commands FAMILY: one command per line that proves the installed
# package works. The macOS app bundle links only `ah` onto PATH. On Linux,
# agent-harbor brings `ah` and `oq`, and agentharborfs-fuse through its
# agent-harbor-fs dependency, and the Electron app's launcher must exist in
# the activated payload; it is not started. The bundled Electron is a glibc
# build that does not run on musl, so Alpine has no app check
# (specs/Packaging.md § Native Installation Flow, step 6).
verify_commands() {
  if [[ "$1" == "darwin" ]]; then
    echo "ah --version"
    return 0
  fi
  printf '%s\n' "ah --version" "oq --version" "agentharborfs-fuse --help"
  if [[ "$1" != "alpine" ]]; then
    echo "test -e ${ACTIVATED_ROOT}/opt/agent-harbor/electron/agent-harbor-gui"
  fi
}

# keyring_owner_query FAMILY: the keyring files whose owner step 6 checks,
# one "PM PATH PACKAGE" line each: the package manager, the file and the
# keyring package that must own it. Nothing on macOS.
keyring_owner_query() {
  local pin
  case "$1" in
  debian) echo "apt ${APT_KEYRING_PATH} ${KEYRING_PACKAGE}" ;;
  fedora | rhel) echo "$(detect_package_manager "$1") ${RPM_KEYRING_PATH} ${KEYRING_PACKAGE}" ;;
  arch) echo "pacman ${PACMAN_KEYRING_PATH} ${PACMAN_KEYRING_PACKAGE}" ;;
  alpine)
    for pin in ${APK_KEY_PINS:-}; do
      echo "apk ${APK_KEYS_DIR}/${pin%%=*} ${APK_KEYS_PACKAGE}"
    done
    ;;
  esac
}

# owner_query_command PM PATH: the owner query of PM, as it is displayed.
owner_query_command() {
  case "$1" in
  apt) echo "dpkg-query -S $2" ;;
  pacman) echo "pacman -Qqo $2" ;;
  apk) echo "apk info -q --who-owns $2" ;;
  *) echo "rpm -qf $2" ;;
  esac
}

# verify_installation FAMILY: run verify_commands, then check that the
# family's keyring package owns each keyring file (keyring_owner_query); a
# failure fails the installation. --dry-run prints them.
# Verification is never skipped: the former --skip-verify was dropped
# (operator decision 2026-11-20).
verify_installation() {
  local family="$1" cmd query owner pm path package
  query="$(keyring_owner_query "$family")"
  if [[ "$DRY_RUN" == "true" ]]; then
    step "Dry run: verification would run"
    verify_commands "$family"
    while read -r pm path package; do
      [[ -n "$pm" ]] || continue
      echo "$(owner_query_command "$pm" "$path")  # must name ${package}"
    done <<<"$query"
    return 0
  fi
  step "Verifying ${PACKAGE}"
  # Each command's stdin is /dev/null, not the list this loop reads.
  while IFS= read -r cmd; do
    # shellcheck disable=SC2086 # each line is a command and its arguments
    if ! $cmd </dev/null >/dev/null 2>&1; then
      error "Verification failed: '${cmd}' did not succeed."
      error "If a command is not on PATH yet, start a new shell and run it again."
      return 1
    fi
    info "Verified: ${cmd}"
  done < <(verify_commands "$family")
  while read -r pm path package; do
    [[ -n "$pm" ]] || continue
    owner="$(keyring_owner "$pm" "$path" || true)"
    if [[ "$owner" != "$package" ]]; then
      error "Verification failed: ${path} belongs to ${owner:-no package}, not ${package}."
      return 1
    fi
    info "Verified: ${path} belongs to ${package}"
  done <<<"$query"
}

# ripgrep_fix_hint FAMILY: how to install ripgrep on a host of this family.
# RHEL 9 and its rebuilds ship it only in EPEL
# (https://docs.fedoraproject.org/en-US/epel/getting-started/).
ripgrep_fix_hint() {
  case "$1" in
  debian) echo "sudo apt-get install ripgrep" ;;
  fedora) echo "sudo dnf install ripgrep" ;;
  rhel) echo "enable EPEL (https://docs.fedoraproject.org/en-US/epel/getting-started/), then: sudo dnf install ripgrep" ;;
  arch) echo "sudo pacman -S ripgrep" ;;
  alpine) echo "sudo apk add ripgrep" ;;
  *) echo "install ripgrep" ;;
  esac
}

# note_missing_ripgrep FAMILY: after an install, tell a host without `rg` on
# PATH that nothing fails and how to install it. ripgrep is a soft dependency
# of agent-harbor-ai-tools in every format (specs/Packaging.md § System
# Dependencies, "agent-harbor-ai-tools"), so a host whose repositories lack it
# (RHEL 9 without EPEL) or that skipped weak dependencies installs without it.
# A dry run installs nothing and prints nothing.
note_missing_ripgrep() {
  [[ "$DRY_RUN" == "true" ]] && return 0
  has_cmd rg && return 0
  warn "ripgrep (rg) is not installed. Nothing fails without it: the bundled Codex searches with grep and find instead, which is slower on a large tree. To install it: $(ripgrep_fix_hint "$1")"
}

# print_unsupported_routes REASON: stop, before any change, on a host the
# native packages do not serve, and name the routes that do exist.
print_unsupported_routes() {
  error "$1"
  cat >&2 <<EOF
Nothing was installed. Agent Harbor is also available as:
  - the portable Linux tarball (x86_64, no root needed):
      https://downloads.agent-harbor.com/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz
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

# check_existing_installation: when Agent Harbor is installed (on Linux the
# agent-harbor package; an agent-harbor-fs alone does not count; on macOS the
# app's `ah` on PATH), say so and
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
    package_installed "$pm" "$PACKAGE" || return 0
    version="$(installed_package_version "$pm" "$PACKAGE")"
  fi
  what="Agent Harbor${version:+ ${version}} is installed"
  info "Installed: ${PACKAGE}${version:+ ${version}}"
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
