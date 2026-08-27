# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# shellcheck shell=bash
#
# Sourced via BASH_ENV by scripts/nix-env.sh (the Justfile shell) so every
# recipe and the scripts they call get a `nix` wrapper that points the
# `platform` flake input at the on-disk checked-out submodule for `build`,
# `bundle`, and `eval`.
#
# Why: M0d made ah-rest-server depend on ah-platform-api, which lives in the
# `platform` git submodule. nix flakes exclude submodule content from the flake
# source, and cargo resolves the WHOLE workspace before building any member, so
# every Rust nix build needs platform/crates present. `self.submodules` is not an
# option (nix would re-fetch the private agent-harbor-public submodule from its
# remote, which CI's nix cannot authenticate), and git+file submodule inputs are
# banned (flake.nix narHash warning). So we pass
# `--override-input platform path:$AH_PLATFORM_DIR` to use the on-disk submodule
# (the superproject's gitlink checkout) — no remote fetch, no auth, only
# `platform`. The override is harmless for builds that don't use the input.

nix() {
  if [ -n "${AH_PLATFORM_DIR:-}" ] && [ -d "${AH_PLATFORM_DIR}/crates" ] &&
    { case " $* " in *" build "* | *" bundle "* | *" eval "*) true ;; *) false ;; esac } then
    command nix "$@" --override-input platform "path:${AH_PLATFORM_DIR}"
  else
    command nix "$@"
  fi
}
export -f nix 2>/dev/null || true
