# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# /etc/profile.d/ah-hub-onboarding.sh: on an interactive login of the Agent
# Harbor 1-Click Droplet, offer to print the one-time bootstrap token right away
# (the MOTD only describes how). POSIX sh: login shells source this file, so it
# is a function (a sourced file cannot portably `return` early at top level).

ah_hub_onboarding() {
  case $- in
  *i*) ;;
  *) return 0 ;;
  esac
  # Only a person at a terminal, only an unclaimed hub with a mounted volume.
  [ -t 0 ] && [ -t 1 ] || return 0
  [ -e /var/lib/ah/bootstrap/redeemed.marker ] && return 0
  mountpoint -q /var/lib/ah 2>/dev/null || return 0
  command -v ah >/dev/null 2>&1 || return 0

  printf 'Show the one-time Agent Harbor bootstrap token now? [y/N] '
  read -r answer || answer=n
  case $answer in
  y | Y | yes | YES) sudo ah server bootstrap-token ;;
  esac
}

ah_hub_onboarding
unset -f ah_hub_onboarding
unset answer
