#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
repo_root="$(cd "${script_dir}/.." && pwd -P)"
log_dir="${AH_TEST_LOG_DIR:-${repo_root}/test-logs/ah-migrate-reproducibility}"
mkdir -p "$log_dir"
log_path="$(mktemp "${log_dir}/run.XXXXXX.log")"

read_metadata() {
  local store_path="$1"
  local metadata

  metadata="$(command nix path-info --json "$store_path")"
  jq -er --arg path "$store_path" '
    if type == "object"
      and length == 1
      and has($path)
      and (.[$path].narHash | type == "string")
      and (.[$path].narHash | startswith("sha256-"))
      and (.[$path].narSize | type == "number")
      and (.[$path].narSize > 0)
    then [.[$path].narHash, (.[$path].narSize | tostring)] | @tsv
    else error("expected exactly one complete Nix path-info record")
    end
  ' <<<"$metadata"
}

run_test() {
  local current_system
  local installable=".#packages.x86_64-linux.ah-migrate"
  local initial_path
  local rebuilt_path
  local initial_metadata
  local rebuilt_metadata
  local initial_nar_hash
  local initial_nar_size
  local rebuilt_nar_hash
  local rebuilt_nar_size
  local independently_hashed_nar
  local platform_dir="${AH_PLATFORM_DIR:-${repo_root}/platform}"
  local platform_gitlink
  local platform_head
  local platform_lock
  local platform_override_metadata
  local platform_override_nar_hash
  local -a platform_override=()

  current_system="$(command nix eval --impure --raw --expr builtins.currentSystem)"
  if [[ "$current_system" != "x86_64-linux" ]]; then
    printf 'ah-migrate reproducibility is a Linux x86_64 package gate; got %s\n' "$current_system" >&2
    return 64
  fi

  if [[ ! -d "${platform_dir}/crates" ]]; then
    printf 'platform checkout is absent or incomplete: %s\n' "$platform_dir" >&2
    return 66
  fi
  platform_dir="$(cd "$platform_dir" && pwd -P)"
  platform_lock="$(
    jq -er '
      .nodes.platform.locked
      | select(
          .type == "github"
          and .owner == "agent-harbor"
          and .repo == "platform"
          and (.rev | type == "string" and length == 40)
          and (.narHash | type == "string" and startswith("sha256-"))
        )
      | [.rev, .narHash]
      | @tsv
    ' "${repo_root}/flake.lock"
  )"
  IFS=$'\t' read -r platform_head platform_override_nar_hash <<<"$platform_lock"
  platform_gitlink="$(git -C "$repo_root" rev-parse HEAD:platform)"
  if [[ "$platform_gitlink" != "$platform_head" ]]; then
    printf 'platform lock does not match the committed gitlink %s\n' \
      "$platform_gitlink" >&2
    return 65
  fi
  if [[ "$(git -C "$platform_dir" rev-parse HEAD)" != "$platform_head" ]]; then
    printf 'platform checkout does not match the locked revision %s\n' "$platform_head" >&2
    return 65
  fi
  if [[ -n "$(git -C "$platform_dir" status --porcelain --untracked-files=normal)" ]]; then
    printf 'platform checkout must be clean for exact Git-source normalization\n' >&2
    return 65
  fi

  # GitHub Actions checks out the authenticated private submodule at depth one.
  # Nix refuses any shallow Git repository unless the input declares it, even
  # when the requested rev is HEAD. A git+file input still archives only that
  # exact committed tree, and the NAR comparison below proves the shallow local
  # checkout is identical to the private locked GitHub input.
  platform_override=(
    --override-input platform
    "git+file:${platform_dir}?rev=${platform_head}&shallow=1"
  )
  platform_override_metadata="$(
    command nix --extra-experimental-features 'nix-command flakes' \
      flake metadata --json . "${platform_override[@]}"
  )"
  if [[ "$(jq -er '.locks.nodes.platform.locked.shallow' <<<"$platform_override_metadata")" != "true" ]]; then
    printf 'local platform Git source was not declared shallow\n' >&2
    return 1
  fi
  if [[ "$(jq -er '.locks.nodes.platform.locked.narHash' <<<"$platform_override_metadata")" != "$platform_override_nar_hash" ]]; then
    printf 'local platform Git source does not match the locked NAR hash\n' >&2
    return 1
  fi

  printf 'Building exact installable: %s\n' "$installable"
  initial_path="$(
    command nix --extra-experimental-features 'nix-command flakes' \
      build --accept-flake-config --no-link --print-out-paths \
      "$installable" "${platform_override[@]}"
  )"
  if [[ -z "$initial_path" || "$initial_path" == *$'\n'* || "$initial_path" != /nix/store/* ]]; then
    printf 'initial build returned an invalid output path: %q\n' "$initial_path" >&2
    return 65
  fi

  initial_metadata="$(read_metadata "$initial_path")"
  IFS=$'\t' read -r initial_nar_hash initial_nar_size <<<"$initial_metadata"
  independently_hashed_nar="$(command nix hash path --sri "$initial_path")"
  if [[ "$independently_hashed_nar" != "$initial_nar_hash" ]]; then
    printf 'initial NAR hash disagreement: path-info=%s nix-hash=%s\n' \
      "$initial_nar_hash" "$independently_hashed_nar" >&2
    return 1
  fi
  printf 'Initial realization: path=%s narHash=%s narSize=%s\n' \
    "$initial_path" "$initial_nar_hash" "$initial_nar_size"

  # --rebuild does not trust or reuse the registered realization: Nix builds
  # the same derivation again in a fresh build directory and byte-compares the
  # result with the existing store path.  A nondeterministic ELF therefore
  # fails this command even though its input-addressed store name is unchanged.
  # Keep a differing realization as <store-path>.check so a failure can be
  # inspected instead of losing the only independently rebuilt artifact.
  printf 'Rebuilding independently with Nix --rebuild comparison semantics\n'
  rebuilt_path="$(
    command nix --extra-experimental-features 'nix-command flakes' \
      build --accept-flake-config --no-link --print-out-paths --rebuild --keep-failed \
      "$installable" "${platform_override[@]}"
  )"
  if [[ "$rebuilt_path" != "$initial_path" ]]; then
    printf 'rebuild output path changed: initial=%s rebuilt=%s\n' \
      "$initial_path" "$rebuilt_path" >&2
    return 1
  fi

  rebuilt_metadata="$(read_metadata "$rebuilt_path")"
  IFS=$'\t' read -r rebuilt_nar_hash rebuilt_nar_size <<<"$rebuilt_metadata"
  independently_hashed_nar="$(command nix hash path --sri "$rebuilt_path")"
  if [[ "$independently_hashed_nar" != "$rebuilt_nar_hash" ]]; then
    printf 'rebuilt NAR hash disagreement: path-info=%s nix-hash=%s\n' \
      "$rebuilt_nar_hash" "$independently_hashed_nar" >&2
    return 1
  fi
  if [[ "$rebuilt_nar_hash" != "$initial_nar_hash" || "$rebuilt_nar_size" != "$initial_nar_size" ]]; then
    printf 'NAR identity changed: initial=%s/%s rebuilt=%s/%s\n' \
      "$initial_nar_hash" "$initial_nar_size" "$rebuilt_nar_hash" "$rebuilt_nar_size" >&2
    return 1
  fi

  printf 'Rebuilt realization: path=%s narHash=%s narSize=%s\n' \
    "$rebuilt_path" "$rebuilt_nar_hash" "$rebuilt_nar_size"
}

set +e
(
  set -euo pipefail
  cd "$repo_root"
  run_test
) >"$log_path" 2>&1
status=$?
set -e

log_size="$(wc -c <"$log_path")"
if ((status != 0)); then
  printf 'FAIL: ah-migrate reproducibility gate (log: %s, %s bytes)\n' \
    "$log_path" "$log_size" >&2
  exit "$status"
fi

printf 'PASS: ah-migrate rebuilt with identical NAR identity (log: %s, %s bytes)\n' \
  "$log_path" "$log_size"
