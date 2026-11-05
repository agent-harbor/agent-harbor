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
# requiring no remote fetch or credentials.
#
# Release invocations (AH_BUILD_CHANNEL=release) cannot use that override: an
# input override changes the lock without writing it, and Nix then drops
# `self.rev` even from a clean tree, so every release output refuses the source
# (nix/packages.nix `releaseChannelEnv`). They instead pass Nix a reference
# lock file (`--reference-lock-file`, with `--no-update-lock-file`): the
# committed flake.lock with only the platform node's `locked` entry pointing at
# the same authenticated local Git revision and NAR. The lock Nix evaluates is
# then unchanged, so `self.rev` (or `self.dirtyRev`) still describes the
# superproject and the release guard keeps judging the real tree, while Nix
# fetches platform from the local checkout and verifies its NAR itself. Using
# the canonical `github:` lock entry instead needs either GitHub credentials
# or a still-valid, unrooted copy of the source in the store; the release
# dry run 41732659870 had neither and failed with HTTP 404 (BPP-M2h).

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
  AH_PLATFORM_SOURCE_LOCK="$lock_file"
  AH_PLATFORM_SOURCE_URL="file://${platform_dir}"
}

# Print the release reference lock: the committed lock with the platform node
# locked to the local Git source that ah_platform_source_ref just authenticated
# (same rev, NAR and modification time). `original` is unchanged, so Nix reuses
# this entry rather than re-locking it, and verifies the NAR when it fetches.
ah_platform_release_lock() {
  jq -e --arg url "$AH_PLATFORM_SOURCE_URL" \
    '.nodes.platform.locked |= {type: "git", url: $url, rev, narHash, lastModified, shallow: true}' \
    "$AH_PLATFORM_SOURCE_LOCK"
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
    # Evaluate an unchanged lock whose platform entry names the authenticated
    # local source (see the header): no remote fetch, no reliance on an
    # unrooted store path, and `self.rev`/`self.dirtyRev` stay intact so the
    # release derivations still refuse a dirty or revisionless superproject.
    # --no-update-lock-file makes Nix fail rather than silently re-lock.
    local release_lock_dir release_lock status=0
    # Nix refuses a --reference-lock-file path with a symlink in it (`error: path
    # '/tmp' is a symlink`), and on macOS /tmp and /var are symlinks, so canonicalize
    # the directory as ah_platform_source_ref does for the platform checkout.
    release_lock_dir="$(cd "${TMPDIR:-/tmp}" && pwd -P)" || {
      ah_platform_source_error 'cannot resolve release reference lock directory'
      return 66
    }
    release_lock="$(mktemp "${release_lock_dir}/ah-platform-release-lock.XXXXXX")" || {
      ah_platform_source_error 'cannot create release reference lock file'
      return 66
    }
    if ! ah_platform_release_lock >"$release_lock"; then
      rm -f "$release_lock"
      ah_platform_source_error 'cannot write release reference lock file'
      return 66
    fi
    command nix "$@" --reference-lock-file "$release_lock" --no-update-lock-file || status=$?
    rm -f "$release_lock"
    return "$status"
  else
    command nix "$@" --override-input platform "$AH_PLATFORM_OVERRIDE_REF"
  fi
}
export -f ah_platform_source_error ah_platform_source_ref ah_platform_release_lock nix
