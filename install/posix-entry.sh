#!/bin/sh
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words doas
#
# The POSIX sh entry of the bundled install script.
# scripts/bundle-install-script.sh replaces the `# @INSTALLER_BODY@` line
# below with the bash installer (install/lib/common.sh, install-native.sh
# and install.sh). The result is the file served at
# https://install.agent-harbor.com; this file alone is not runnable.
#
# Usage: curl -fsSL https://install.agent-harbor.com | sh
#        curl -fsSL https://install.agent-harbor.com | sh -s -- --help
#
# This first part is POSIX sh, so the script runs under whatever sh is: dash
# on Debian and Ubuntu, busybox ash on Alpine, bash elsewhere. It finds bash,
# installing it on Alpine after confirmation, and runs the installer, which is
# bash, from the here-document below. Everything runs from the last line only,
# inside functions, so a download cut short runs nothing.

ah_entry_say() {
  printf '%s\n' "$*" >&2
}

# ah_entry_is_alpine: the host is Alpine (os-release ID or ID_LIKE; without
# os-release, /etc/alpine-release). OS_RELEASE_FILE is the tests' seam.
ah_entry_is_alpine() {
  ah_osr="${OS_RELEASE_FILE:-/etc/os-release}"
  if [ -r "$ah_osr" ]; then
    ah_words="$(
      # shellcheck source=/dev/null
      . "$ah_osr" >/dev/null 2>&1
      printf '%s %s' "${ID:-}" "${ID_LIKE:-}"
    )"
    case " $ah_words " in *" alpine "*) return 0 ;; esac
    return 1
  fi
  [ -f /etc/alpine-release ]
}

# ah_entry_install_bash YES DRY_RUN: install bash on Alpine, confirmed like
# every other change (--yes answers yes; with no terminal and no --yes, stop).
# Elsewhere, stop before any change and say what is needed.
ah_entry_install_bash() {
  if ! ah_entry_is_alpine; then
    ah_entry_say "This installer needs bash, and this system has none."
    ah_entry_say "Install bash with your package manager, then run the installer again. Nothing was changed."
    return 1
  fi
  if [ "$(id -u)" = "0" ]; then
    ah_cmd="apk add bash"
  elif command -v sudo >/dev/null 2>&1; then
    ah_cmd="sudo apk add bash"
  elif command -v doas >/dev/null 2>&1; then
    ah_cmd="doas apk add bash"
  else
    ah_entry_say "This installer needs bash: run 'apk add bash' as root, then run the installer again. Nothing was changed."
    return 1
  fi
  if [ "$2" = "true" ]; then
    ah_entry_say "[DRY RUN] This installer needs bash, which is not installed. It would first run:"
    printf '%s\n' "$ah_cmd"
    ah_entry_say "The rest of the plan is shown once bash is installed. Nothing was changed."
    exit 0
  fi
  ah_entry_say "This installer needs bash, which is not installed. It will run:"
  ah_entry_say "  $ah_cmd"
  if [ "$1" != "true" ]; then
    # Opening /dev/tty fails without a controlling terminal (CI, detached).
    if (exec </dev/tty) 2>/dev/null; then
      printf '[CONFIRM] Do you want to proceed? [Y/n] ' >&2
      ah_answer=""
      read -r ah_answer </dev/tty || ah_answer="n"
      case "$ah_answer" in
      "" | y | Y | yes | Yes | YES) ;;
      *)
        ah_entry_say "Declined. Nothing was changed."
        return 1
        ;;
      esac
    else
      ah_entry_say "There is no terminal to confirm it on: run that command yourself, or run the installer with --yes. Nothing was changed."
      return 1
    fi
  fi
  if ! $ah_cmd; then
    ah_entry_say "'$ah_cmd' failed."
    return 1
  fi
  if ! command -v bash >/dev/null 2>&1; then
    ah_entry_say "bash is still not on PATH after '$ah_cmd'."
    return 1
  fi
}

# ah_entry_refuse_windows: on Windows, under Git Bash (MINGW*), MSYS2 (MSYS*)
# or Cygwin (CYGWIN*), stop before any change and name the PowerShell installer
# (specs/Packaging.md, Windows Install Script), whatever the arguments. These
# shells have bash, curl and sh, so without this the installer would go on to
# probe for a Linux distribution that is not there.
ah_entry_refuse_windows() {
  case "$(uname -s 2>/dev/null)" in
  MINGW* | MSYS* | CYGWIN*) ;;
  *) return 0 ;;
  esac
  ah_entry_say "This installer is for Linux and macOS. Nothing was changed."
  ah_entry_say "On Windows, run in PowerShell: irm https://install.agent-harbor.com/windows | iex"
  exit 1
}

ah_entry_main() {
  ah_entry_refuse_windows
  ah_yes="false"
  ah_dry="false"
  if [ "${NO_CONFIRM:-}" = "true" ]; then ah_yes="true"; fi
  if [ "${DRY_RUN:-}" = "true" ]; then ah_dry="true"; fi
  for ah_arg in "$@"; do
    case "$ah_arg" in
    --yes | -y | --no-confirm) ah_yes="true" ;;
    --dry-run) ah_dry="true" ;;
    esac
  done
  if ! command -v bash >/dev/null 2>&1; then
    ah_entry_install_bash "$ah_yes" "$ah_dry" || exit 1
  fi
  ah_entry_run_bash "$@"
}

# The bash installer reads its own text from the here-document on stdin; it
# asks its questions on /dev/tty.
ah_entry_run_bash() {
  exec bash -s -- "$@" <<'AH_INSTALLER_BASH_BODY'
# @INSTALLER_BODY@
AH_INSTALLER_BASH_BODY
}

ah_entry_main "$@"
