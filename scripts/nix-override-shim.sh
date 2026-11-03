# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# shellcheck shell=bash
#
# Sourced via BASH_ENV by scripts/nix-env.sh (the Justfile shell) so every
# recipe and the scripts they call get a `nix` wrapper that points the
# `platform` flake input at the on-disk checked-out submodule for `build`,
# `bundle`, `eval`, and `derivation show`.
#
# Why: M0d made ah-rest-server depend on ah-platform-api, which lives in the
# `platform` git submodule. nix flakes exclude submodule content from the flake
# source, and cargo resolves the WHOLE workspace before building any member, so
# every Rust nix build needs platform/crates present. `self.submodules` is not an
# option (nix would re-fetch the private agent-harbor-public submodule from its
# remote, which CI's nix cannot authenticate). A moving `git+file` input in
# flake.nix is banned because it is not an immutable release identity; the
# command-line override below is locked to the committed gitlink and NAR. So
# we pass
# `--override-input platform git+file:$AH_PLATFORM_DIR?rev=$gitlink&shallow=1`
# to use the exact on-disk Git source, not an unsealed `path:` snapshot. This
# keeps the local override's NAR identical to the committed private lock while
# requiring no remote fetch or credentials. Release invocations authenticate
# and cache that same NAR, then retain the canonical lock instead of overriding
# it, so Nix preserves the superproject's committed-source identity.

ah_platform_source_error() {
  printf 'Nix platform source identity failed: %s\n' "$1" >&2
  return 66
}

ah_platform_source_ref() {
  local platform_dir repo_root superproject_root lock_file
  local lock_rev lock_nar lock_last_modified gitlink checkout_head checkout_status
  local fetched_metadata fetched_nar fetched_last_modified

  if [[ -z "${AH_PLATFORM_DIR:-}" || ! -d "${AH_PLATFORM_DIR}/crates" ]]; then
    ah_platform_source_error 'missing platform Git checkout'
    return 66
  fi
  platform_dir="$(cd "$AH_PLATFORM_DIR" && pwd -P)" || {
    ah_platform_source_error 'cannot resolve platform checkout path'
    return 66
  }
  repo_root="$(dirname "$platform_dir")"
  superproject_root="$(git -C "$repo_root" rev-parse --show-toplevel 2>/dev/null)" || {
    ah_platform_source_error 'missing superproject Git source'
    return 66
  }
  if [[ "$superproject_root" != "$repo_root" ]]; then
    ah_platform_source_error 'platform checkout is not adjacent to the superproject'
    return 66
  fi
  lock_file="${repo_root}/flake.lock"
  lock_rev="$(jq -er '.nodes.platform.locked | select(.type == "github" and .owner == "agent-harbor" and .repo == "platform") | .rev' "$lock_file")" || {
    ah_platform_source_error 'missing locked platform revision'
    return 66
  }
  lock_nar="$(jq -er '.nodes.platform.locked.narHash' "$lock_file")" || {
    ah_platform_source_error 'missing locked platform NAR'
    return 66
  }
  lock_last_modified="$(jq -er '.nodes.platform.locked.lastModified' "$lock_file")" || {
    ah_platform_source_error 'missing locked platform modification time'
    return 66
  }
  if [[ ! "$lock_rev" =~ ^[[:xdigit:]]{40}$ || ! "$lock_nar" == sha256-* || ! "$lock_last_modified" =~ ^[0-9]+$ ]]; then
    ah_platform_source_error 'malformed locked platform identity'
    return 66
  fi

  gitlink="$(git -C "$repo_root" rev-parse HEAD:platform 2>/dev/null)" || {
    ah_platform_source_error 'missing committed platform gitlink'
    return 66
  }
  checkout_head="$(git -C "$platform_dir" rev-parse HEAD 2>/dev/null)" || {
    ah_platform_source_error 'missing checkout Git HEAD'
    return 66
  }
  checkout_status="$(git -C "$platform_dir" status --porcelain --untracked-files=normal 2>/dev/null)" || {
    ah_platform_source_error 'cannot inspect platform checkout cleanliness'
    return 66
  }
  if [[ "$gitlink" != "$lock_rev" || "$checkout_head" != "$gitlink" || -n "$checkout_status" ]]; then
    ah_platform_source_error 'gitlink, lock, checkout, or clean-tree identity differs'
    return 66
  fi

  # fetchTree authenticates the exact local Git source against the immutable
  # lock before ANY publisher/evaluator runs. Inputs enter via environment,
  # never interpolated Nix source; the command bypasses this wrapper itself.
  fetched_metadata="$(
    AH_PLATFORM_DIR="$platform_dir" AH_PLATFORM_REV="$lock_rev" \
      command nix eval --json --impure --expr \
      'let tree = builtins.fetchTree { type = "git"; url = "file://" + builtins.getEnv "AH_PLATFORM_DIR"; rev = builtins.getEnv "AH_PLATFORM_REV"; shallow = true; }; in { narHash = tree.narHash; lastModified = tree.lastModified; }'
  )" || {
    ah_platform_source_error 'cannot authenticate local platform Git NAR'
    return 66
  }
  fetched_nar="$(jq -er '.narHash' <<<"$fetched_metadata")" || {
    ah_platform_source_error 'missing authenticated local platform NAR'
    return 66
  }
  fetched_last_modified="$(jq -er '.lastModified' <<<"$fetched_metadata")" || {
    ah_platform_source_error 'missing authenticated local platform modification time'
    return 66
  }
  if [[ "$fetched_nar" != "$lock_nar" || "$fetched_last_modified" != "$lock_last_modified" ]]; then
    ah_platform_source_error 'local platform Git NAR or modification time differs from lock'
    return 66
  fi

  AH_PLATFORM_OVERRIDE_REF="git+file:${platform_dir}?rev=${gitlink}&shallow=1"
}

nix() {
  case " $* " in
  *" build "* | *" bundle "* | *" eval "* | *" derivation show "*) ;;
  *)
    command nix "$@"
    return
    ;;
  esac
  if [[ -z "${AH_PLATFORM_DIR:-}" ]]; then
    command nix "$@"
    return
  fi
  ah_platform_source_ref || return 66
  if [[ "${AH_BUILD_CHANNEL:-}" == release ]]; then
    # fetchTree above has already placed the authenticated, exact locked NAR
    # in the store. Nix can use that source under its original locked identity
    # without fetching the private remote. An unwritten input override would
    # instead remove self.rev even from a clean source and make the release
    # derivations correctly refuse it. Keep their committed-source guard intact.
    command nix "$@" --no-update-lock-file
  else
    command nix "$@" --override-input platform "$AH_PLATFORM_OVERRIDE_REF"
  fi
}
export -f ah_platform_source_error ah_platform_source_ref nix
