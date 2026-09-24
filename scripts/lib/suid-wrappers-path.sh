#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Put NixOS's setuid wrapper directory ahead of everything else on PATH.
#
# On NixOS the privileged helpers this repo relies on -- `sudo`, `mount`,
# `umount`, `fusermount3`, `newuidmap`/`newgidmap` -- exist twice: the plain
# store binary exposed through `/run/current-system/sw/bin`, and the setuid
# wrapper in `/run/wrappers/bin`. Only the wrapper can actually escalate.
# `/etc/set-environment` gets this right, but any later `export PATH=...`
# that prepends `/run/current-system/sw/bin` (nix.sh, home-manager session
# vars, a hand-rolled zshrc) silently shadows the wrappers, and every
# escalation then dies with:
#
#   sudo: /run/current-system/sw/bin/sudo must be owned by uid 0
#         and have the setuid bit set
#
# `nix develop` preserves the relative order of the inherited PATH entries,
# so a broken ordering survives into the dev shell and every `just` recipe.
# Prepending here is safe and idempotent: the directory contains nothing but
# setuid wrappers, so it can never shadow a dev-shell-provided tool. It is a
# no-op off NixOS, where the directory does not exist.
ah_prepend_suid_wrappers_path() {
  local wrappers="/run/wrappers/bin"

  [ -d "$wrappers" ] || return 0

  case ":$PATH:" in
  "$wrappers:"*) return 0 ;;
  esac

  # Drop any later occurrence so the directory appears exactly once.
  local cleaned=":$PATH:"
  cleaned="${cleaned//:$wrappers:/:}"
  cleaned="${cleaned#:}"
  cleaned="${cleaned%:}"

  export PATH="$wrappers${cleaned:+:$cleaned}"
}

ah_prepend_suid_wrappers_path
