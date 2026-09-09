#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 Layer-4 starting-point materialization stage. Runs INSIDE a
# devcontainer (or VM) that was already built from the Layer-3
# project image and produces a per-commit image snapshot.
#
# Mirrors the substance of `scripts/dev-vm/stage3-starting-point.sh`
# minus the `vm_ssh`/`vm_scp` wrappers and the macOS-specific
# `nixpkgs#macfuse-stubs` build (FSKit is macOS-only).
#
# Modes (driven by AH_STARTING_POINT_MODE):
#   clean (default) — check out the requested ref, drop uncommitted changes
#   dirty           — check out the requested ref, then apply the serialized
#                     ah-workspace-delta payload unless it was already applied
#                     by an earlier bootstrap step. This stage never copies a
#                     host share over the guest workspace.
#
# Expected env:
#   AH_PROJECT_BUILD_ROOT — writable guest-local checkout. Defaults to
#                            `$HOME/agent-harbor`.
#   AH_PROJECT_ROOT       — deprecated alias for AH_PROJECT_BUILD_ROOT.
#   AH_STARTING_POINT_MODE — `clean` (default) or `dirty`.
#   AH_STARTING_POINT_REF  — the commit ref to materialise in clean
#                            mode. Defaults to `HEAD`.
#   AH_WORKSPACE_DELTA_APPLIED — must be `1` for dirty mode, set only
#                                after applying an ah-workspace-delta
#                                payload inside this environment.
#   AH_WORKSPACE_DELTA_FILE    — serialized ah-workspace-delta JSON payload
#                                copied into the VM/container for dirty mode.

set -euo pipefail

USER_HOME="${HOME:-}"
if [[ -z "$USER_HOME" ]]; then
  USER_HOME="$(cd ~ && pwd)"
fi

export PATH="/usr/local/bin:$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/nix/var/nix/profiles/default/bin:/run/wrappers/bin:/run/current-system/sw/bin:/bin:/usr/bin:$PATH"
PROJECT_ROOT="${AH_PROJECT_BUILD_ROOT:-${AH_PROJECT_ROOT:-$USER_HOME/agent-harbor}}"
MODE="${AH_STARTING_POINT_MODE:-clean}"
TARGET_REF="${AH_STARTING_POINT_REF:-HEAD}"
BUILD_COMMAND="${AH_STARTING_POINT_BUILD_COMMAND:-cargo check --workspace --all-targets --locked}"
VERIFY_COMMAND="${AH_STARTING_POINT_VERIFY_COMMAND:-cargo check --workspace --quiet}"
BUNDLE_MANIFEST="${AH_STARTING_POINT_BUNDLE_MANIFEST:-/tmp/ah-vm-build/git-bundles/manifest.tsv}"
SUPERPROJECT_BUNDLE="${AH_STARTING_POINT_SUPERPROJECT_BUNDLE:-/tmp/ah-vm-build/git-bundles/superproject.bundle}"
WORKSPACE_DELTA_FILE="${AH_WORKSPACE_DELTA_FILE:-/tmp/ah-vm-build/workspace-delta/dirty.json}"

ah_starting_point_reset_submodules_to_gitlinks() {
  if [[ ! -f .gitmodules ]]; then
    return 0
  fi

  echo ">>> baseline: resetting submodules to superproject gitlinks" >&2
  git submodule init 2>&1 | tail -10 || true

  local entries_file status
  entries_file="$(mktemp "${TMPDIR:-/tmp}/ah-starting-point-submodules.XXXXXX")"
  if git config -z -f .gitmodules --get-regexp '^submodule\..*\.path$' >"$entries_file"; then
    status=0
  else
    status=$?
  fi
  if [[ "$status" != "0" ]]; then
    rm -f "$entries_file"
    if [[ "$status" == "1" ]]; then
      return 0
    fi
    return "$status"
  fi
  if [[ ! -s "$entries_file" ]]; then
    rm -f "$entries_file"
    return 0
  fi

  local failed=0
  local entry path target
  while IFS= read -r -d '' entry; do
    [[ -n "$entry" ]] || continue
    path="${entry#*$'\n'}"
    target="$(git rev-parse "HEAD:$path" 2>/dev/null || true)"
    if [[ -z "$target" ]]; then
      echo "WARN: unable to resolve gitlink for submodule '$path'" >&2
      failed=1
      continue
    fi

    if [[ -d "$path/.git" || -f "$path/.git" ]] && git -C "$path" cat-file -e "$target^{commit}" 2>/dev/null; then
      echo "    $path -> ${target:0:12} (local object)" >&2
      if ! git -C "$path" checkout --detach --force "$target" 2>&1 | tail -3; then
        failed=1
        continue
      fi
      if ! git -C "$path" reset --hard 2>&1 | tail -3; then
        failed=1
        continue
      fi
      git -C "$path" clean -fdx 2>&1 | tail -3 || true
    else
      echo "    $path -> ${target:0:12} (submodule update)" >&2
      if ! git -c protocol.file.allow=always submodule update --init --recursive --force -- "$path" 2>&1 | tail -10; then
        failed=1
      fi
    fi
  done <"$entries_file"
  rm -f "$entries_file"

  return "$failed"
}

ah_starting_point_run_logged() {
  local label="$1"
  shift

  local safe_label
  safe_label="$(printf '%s' "$label" | tr -c 'A-Za-z0-9_.-' '_')"
  local log_file="${TMPDIR:-/tmp}/ah-starting-point-${safe_label}.log"
  rm -f "$log_file"

  local status errexit_was_set=0
  case "$-" in
  *e*)
    errexit_was_set=1
    set +e
    ;;
  esac

  "$@" >"$log_file" 2>&1
  status=$?
  if [[ "$errexit_was_set" == "1" ]]; then
    set -e
  fi

  if [[ "$status" == "0" ]]; then
    tail -10 "$log_file" >&2 || true
    return 0
  fi

  echo "FAIL: $label failed with exit code $status" >&2
  echo "      log: $log_file" >&2
  tail -40 "$log_file" >&2 || true
  return "$status"
}

ah_starting_point_workspace_delta_ah() {
  local candidate="${AH_WORKSPACE_DELTA_AH:-}"

  if [[ -n "$candidate" ]]; then
    if [[ -x "$candidate" ]] && "$candidate" workspace delta apply --help >/dev/null 2>&1; then
      printf '%s\n' "$candidate"
      return 0
    fi
    echo "WARN: AH_WORKSPACE_DELTA_AH='$candidate' is not a usable workspace-delta ah binary" >&2
    return 1
  fi

  local previous=""
  for candidate in /usr/local/bin/ah "$(command -v ah 2>/dev/null || true)"; do
    [[ -n "$candidate" && "$candidate" != "$previous" ]] || continue
    previous="$candidate"
    [[ -x "$candidate" ]] || continue
    if "$candidate" workspace delta apply --help >/dev/null 2>&1; then
      printf '%s\n' "$candidate"
      return 0
    fi
    echo "WARN: ah candidate '$candidate' does not support 'workspace delta apply'" >&2
  done

  return 1
}

ah_starting_point_fetch_superproject() {
  if [[ -r "$SUPERPROJECT_BUNDLE" ]]; then
    echo ">>> baseline: fetching target commit from host git bundle" >&2
    git -c fetch.recurseSubmodules=false fetch --no-tags --recurse-submodules=no "$SUPERPROJECT_BUNDLE" "$TARGET_REF" 2>&1 | tail -10
    git reset --hard FETCH_HEAD 2>&1 | tail -3
    return
  fi

  echo ">>> baseline: checking out $TARGET_REF" >&2
  git -c fetch.recurseSubmodules=false fetch --all --recurse-submodules=no 2>&1 | tail -3 || true
  git reset --hard "$TARGET_REF" 2>&1 | tail -3
}

ah_starting_point_apply_submodule_bundles() {
  if [[ ! -r "$BUNDLE_MANIFEST" ]]; then
    return 0
  fi

  echo ">>> baseline: fetching submodule gitlinks from host git bundles" >&2
  local path bundle commit
  while IFS=$'\t' read -r path bundle commit; do
    [[ -n "${path:-}" && -n "${bundle:-}" && -n "${commit:-}" ]] || continue
    if [[ "$path" = /* || "$path" == *".."* || ! -r "$bundle" ]]; then
      echo "WARN: ignoring invalid submodule bundle entry path='$path' bundle='$bundle'" >&2
      continue
    fi

    if [[ -d "$path/.git" || -f "$path/.git" ]]; then
      git -C "$path" fetch --no-tags "$bundle" "$commit" 2>&1 | tail -5
    else
      rm -rf "$path"
      mkdir -p "$(dirname "$path")"
      git init "$path" 2>&1 | tail -3
      git -C "$path" fetch --no-tags "$bundle" "$commit" 2>&1 | tail -5
    fi
    git -C "$path" checkout --detach --force "$commit" 2>&1 | tail -3
    git -C "$path" reset --hard "$commit" 2>&1 | tail -3
    git -C "$path" clean -fdx 2>&1 | tail -3 || true
  done <"$BUNDLE_MANIFEST"
}

ah_starting_point_force_refresh_tracked_checkouts() {
  echo ">>> baseline: refreshing mismatched attribute-dependent checkout files" >&2
  local refresh_script
  refresh_script="$(
    cat <<'EOF'
set -euo pipefail
repo="$1"
entries="$(mktemp "${TMPDIR:-/tmp}/ah-checkout-eol.XXXXXX")"
trap 'rm -f "$entries"; [[ -z "${paths:-}" ]] || rm -f "$paths"' EXIT
paths="$(mktemp "${TMPDIR:-/tmp}/ah-checkout-refresh.XXXXXX")"

# Keep every NUL-delimited record self-contained and avoid one index-mode
# subprocess per path. These are the documented fields behind --eol:
# https://git-scm.com/docs/git-ls-files#_field_names
format='%(objectmode)%x09%(stage)%x09%(eolinfo:index)%x09%(eolinfo:worktree)%x09%(eolattr)%x09%(path)'
if git -C "$repo" ls-files -z --format="$format" >"$entries"; then
  status=0
else
  status=$?
fi
if [[ "$status" != "0" ]]; then
  printf 'FAIL: unable to inspect checkout EOL state in %q\n' "$repo" >&2
  exit "$status"
fi

# `none` means regular content with no recognized line endings. An empty index
# eolinfo means a non-regular entry; an empty worktree eolinfo can also mean a
# missing regular file:
# https://git-scm.com/docs/git-ls-files#Documentation/git-ls-files.txt---eol
while true; do
  entry=""
  if IFS= read -r -d '' entry; then
    :
  elif [[ -n "$entry" ]]; then
    printf 'FAIL: unterminated git ls-files record in %q\n' "$repo" >&2
    exit 2
  else
    break
  fi
  fields=()
  remainder="$entry"
  for ((field_index = 0; field_index < 5; field_index++)); do
    if [[ "$remainder" != *$'\t'* ]]; then
      printf 'FAIL: malformed git ls-files record in %q\n' "$repo" >&2
      exit 2
    fi
    fields+=("${remainder%%$'\t'*}")
    remainder="${remainder#*$'\t'}"
  done
  index_mode="${fields[0]}"
  index_stage="${fields[1]}"
  index_eol="${fields[2]}"
  worktree_eol="${fields[3]}"
  attributes="${fields[4]}"
  path="$remainder"
  if [[ -z "$path" ]]; then
    printf 'FAIL: empty path in git ls-files record in %q\n' "$repo" >&2
    exit 2
  fi
  case "$index_eol" in
  "" | -text | none | lf | crlf | mixed) ;;
  *)
    printf 'FAIL: malformed index EOL state for %q in %q: %q\n' \
      "$path" "$repo" "$index_eol" >&2
    exit 2
    ;;
  esac
  case "$worktree_eol" in
  "" | -text | none | lf | crlf | mixed) ;;
  *)
    printf 'FAIL: malformed worktree EOL state for %q in %q: %q\n' \
      "$path" "$repo" "$worktree_eol" >&2
    exit 2
    ;;
  esac

  expected_eol=""
  case "$attributes" in
  "" | -text | text | text=auto) ;;
  "text eol=lf" | "text=auto eol=lf") expected_eol="lf" ;;
  "text eol=crlf" | "text=auto eol=crlf") expected_eol="crlf" ;;
  *)
    printf 'FAIL: unsupported checkout EOL attributes for %q in %q: %q\n' \
      "$path" "$repo" "$attributes" >&2
    exit 2
    ;;
  esac

  case "$index_mode" in
  120000 | 160000)
    if [[ -n "$index_eol" || -n "$worktree_eol" || "$index_stage" != "0" ]]; then
      printf 'FAIL: malformed non-regular index entry for %q in %q\n' "$path" "$repo" >&2
      exit 2
    fi
    continue
    ;;
  100644 | 100755)
    if [[ -z "$index_eol" || "$index_stage" != "0" ]]; then
      printf 'FAIL: malformed or non-stage-zero regular index entry for %q in %q\n' \
        "$path" "$repo" >&2
      exit 2
    fi
    ;;
  *)
    printf 'FAIL: unsupported index mode for %q in %q: %s\n' \
      "$path" "$repo" "$index_mode" >&2
    exit 2
    ;;
  esac

  [[ -n "$expected_eol" ]] || continue

  desired_worktree_eol=""
  case "$index_eol:$attributes" in
  none:*)
    # Empty and no-newline blobs have no line ending for checkout to change.
    desired_worktree_eol="none"
    ;;
  -text:text=auto\ eol=*)
    # text=auto suppresses all conversion for content Git classifies binary.
    desired_worktree_eol="-text"
    ;;
  -text:text\ eol=lf)
    # eol=lf copies the index bytes as-is. With eol=crlf, eolinfo cannot tell
    # whether forced-text conversion has already changed lone LF bytes.
    desired_worktree_eol="-text"
    ;;
  -text:text\ eol=crlf)
    printf 'FAIL: cannot verify forced-text CRLF conversion for binary index entry %q in %q: %q\n' \
      "$path" "$repo" "$attributes" >&2
    exit 2
    ;;
  lf:*eol=lf)
    desired_worktree_eol="lf"
    ;;
  lf:*eol=crlf)
    desired_worktree_eol="crlf"
    ;;
  crlf:*)
    # eol=lf preserves index line endings. eol=crlf has nothing to add when
    # every line ending in the index is already CRLF.
    desired_worktree_eol="crlf"
    ;;
  mixed:text=auto\ eol=*)
    # text=auto deliberately leaves content already stored with CRLF bytes
    # unconverted, even when the requested checkout EOL is CRLF.
    desired_worktree_eol="mixed"
    ;;
  mixed:text\ eol=lf)
    desired_worktree_eol="mixed"
    ;;
  mixed:text\ eol=crlf)
    desired_worktree_eol="crlf"
    ;;
  *)
    printf 'FAIL: unsupported checkout EOL combination for %q in %q: %q\n' \
      "$path" "$repo" "$index_eol:$attributes" >&2
    exit 2
    ;;
  esac

  if [[ "$worktree_eol" == "$desired_worktree_eol" ]]; then
    continue
  fi

  printf '    refreshing EOL attributes: %q\n' "$path" >&2
  printf '%s\0' "$path" >>"$paths"
done <"$entries"
if [[ -s "$paths" ]]; then
  git -C "$repo" checkout-index --force -z --stdin <"$paths"
fi
EOF
  )"

  bash -c "$refresh_script" -- "$PWD" || return $?
  if [[ -f .gitmodules ]]; then
    (
      submodule_roots="$(mktemp "${TMPDIR:-/tmp}/ah-checkout-submodules.XXXXXX")"
      trap 'rm -f "$submodule_roots"' EXIT
      if git submodule foreach --quiet --recursive \
        'printf "%s\0" "$(pwd -P)"' >"$submodule_roots"; then
        status=0
      else
        status=$?
      fi
      if [[ "$status" != "0" ]]; then
        printf 'FAIL: unable to enumerate recursive submodules from %q\n' "$PWD" >&2
        exit "$status"
      fi
      while true; do
        submodule_root=""
        if IFS= read -r -d '' submodule_root; then
          :
        elif [[ -n "$submodule_root" ]]; then
          printf 'FAIL: unterminated recursive submodule record from %q\n' "$PWD" >&2
          exit 2
        else
          break
        fi
        if [[ -z "$submodule_root" ]]; then
          printf 'FAIL: empty recursive submodule record from %q\n' "$PWD" >&2
          exit 2
        fi
        bash -c "$refresh_script" -- "$submodule_root" || exit $?
      done <"$submodule_roots"
    ) || return $?
  fi
}

ah_starting_point_require_git_checkout() {
  if ! command -v git >/dev/null 2>&1; then
    echo "FAIL: starting-point materialization requires git on PATH" >&2
    return 1
  fi

  ah_project_mark_git_source_safe "$PROJECT_ROOT" || return 1
  if ! git -C "$PROJECT_ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    echo "FAIL: starting-point materialization requires a usable git checkout at '$PROJECT_ROOT'" >&2
    return 1
  fi
}

ah_starting_point_require_pristine_repo() {
  local repo="$1"
  local label="$2"
  local ignore_submodules_mode="${3:-none}"
  local status status_code

  ah_project_mark_git_source_safe "$repo" || return $?
  if status="$(git -C "$repo" status --short --untracked-files=no --ignore-submodules="$ignore_submodules_mode" 2>&1)"; then
    status_code=0
  else
    status_code=$?
  fi
  if [[ "$status_code" != "0" ]]; then
    echo "FAIL: unable to determine tracked-source cleanliness in $label" >&2
    printf '%s\n' "$status" >&2
    return "$status_code"
  fi
  if [[ -z "$status" ]]; then
    return 0
  fi

  echo "FAIL: clean starting-point materialization left tracked source dirty in $label" >&2
  printf '%s\n' "$status" >&2
  return 1
}

ah_starting_point_require_clean_tracked_source() {
  local submodule_cleanliness_check

  echo ">>> [SC11 starting-point] tracked source cleanliness check" >&2
  ah_starting_point_require_git_checkout || return 1
  ah_starting_point_require_pristine_repo "$PROJECT_ROOT" "superproject" "dirty" || return $?

  if [[ ! -f .gitmodules ]]; then
    return 0
  fi

  submodule_cleanliness_check="$(
    cat <<'EOF'
git config --global --add safe.directory "$(pwd -P)" >/dev/null 2>&1 || true
if status="$(git status --short --untracked-files=no --ignore-submodules=none 2>&1)"; then
  status_code=0
else
  status_code=$?
fi
if [ "$status_code" != "0" ]; then
  echo "FAIL: unable to determine tracked-source cleanliness in submodule '$displaypath'" >&2
  printf "%s\n" "$status" >&2
  exit "$status_code"
fi
if [ -n "$status" ]; then
  echo "FAIL: clean starting-point materialization left tracked source dirty in submodule '$displaypath'" >&2
  printf "%s\n" "$status" >&2
  exit 1
fi
EOF
  )"
  git submodule foreach --quiet --recursive "$submodule_cleanliness_check"
}

ah_starting_point_materialize_vcs_baseline() {
  if [[ ! -d .git && ! -f .git ]]; then
    if [[ ! -r "$SUPERPROJECT_BUNDLE" ]]; then
      echo "FAIL: dependency-only Layer-3 image has no checkout and no bounded superproject bundle was provided" >&2
      return 1
    fi
    git init . 2>&1 | tail -3
  fi
  ah_starting_point_fetch_superproject
  ah_starting_point_apply_submodule_bundles
  ah_starting_point_reset_submodules_to_gitlinks
  git submodule foreach --recursive 'git reset --hard && git clean -fdx' 2>&1 | tail -10 || true
  git clean -fdx \
    -e target/ \
    -e node_modules/ \
    -e .direnv/ \
    -e .ah-layer3-dependencies-primed \
    -e .ah-layer3-checkout-materialized \
    2>&1 | tail -3 || true
  ah_starting_point_force_refresh_tracked_checkouts
}

echo "==> [SC11 starting-point] mode=$MODE ref=$TARGET_REF" >&2
echo "    project root: $PROJECT_ROOT" >&2

if [[ ! -d "$PROJECT_ROOT" ]]; then
  echo "FAIL: project root '$PROJECT_ROOT' missing" >&2
  exit 2
fi
cd "$PROJECT_ROOT"

COMMON=/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh
if [[ ! -r "$COMMON" && -r "$PROJECT_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh" ]]; then
  COMMON="$PROJECT_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh"
fi
if [[ ! -r "$COMMON" ]]; then
  echo "FAIL: shared project bootstrap component missing at '$COMMON'" >&2
  exit 2
fi
# shellcheck source=scripts/dev-vm/stages/agent-harbor-project-common.sh
source "$COMMON"

# 1. Update the in-container worktree per the mode.
case "$MODE" in
clean)
  ah_starting_point_materialize_vcs_baseline
  ;;
dirty)
  if [[ "${AH_WORKSPACE_DELTA_APPLIED:-0}" != "1" ]]; then
    ah_starting_point_materialize_vcs_baseline
    if [[ ! -r "$WORKSPACE_DELTA_FILE" ]]; then
      cat >&2 <<ERR
FAIL: dirty VM/container starting points must be materialized with ah-workspace-delta.
      This stage intentionally refuses to copy a host share into the guest workspace.
      Expected a serialized delta payload at:
        $WORKSPACE_DELTA_FILE
ERR
      exit 4
    fi
    AH_DELTA_BIN="$(ah_starting_point_workspace_delta_ah)" || {
      cat >&2 <<ERR
FAIL: dirty starting point needs a delta-capable ah binary to apply $WORKSPACE_DELTA_FILE.
      The VM/container bootstrap should install the freshly built host binary at /usr/local/bin/ah.
      The selected binary must support:
        ah workspace delta apply
ERR
      exit 4
    }
    echo ">>> dirty mode: applying tracked workspace delta from $WORKSPACE_DELTA_FILE" >&2
    ah_starting_point_run_logged "workspace delta apply" \
      "$AH_DELTA_BIN" workspace delta apply --workspace "$PROJECT_ROOT" --file "$WORKSPACE_DELTA_FILE"
    export AH_WORKSPACE_DELTA_APPLIED=1
  fi
  echo ">>> dirty mode: using pre-applied ah-workspace-delta state" >&2
  if [[ -d .git || -f .git ]]; then
    git status --short >&2
  fi
  ;;
*)
  echo "FAIL: unknown mode '$MODE' (expected: clean|dirty)" >&2
  exit 3
  ;;
esac
ah_starting_point_require_git_checkout

# 2. Source whichever Nix profile exists in this VM/container.
for nix_profile in \
  "$USER_HOME/.nix-profile/etc/profile.d/nix.sh" \
  /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh \
  /etc/profile.d/nix.sh; do
  if [[ -r "$nix_profile" ]]; then
    # shellcheck disable=SC1090
    source "$nix_profile"
    break
  fi
done

# 3. Warm the workspace with the project-configured starting-point build
# command. The public starting-point spec deliberately makes this
# configurable because AH cannot safely infer the right build system or
# cache/size tradeoff for every project.
echo ">>> warming workspace ($BUILD_COMMAND)" >&2
if [[ -f flake.nix && -n "${BUILD_COMMAND//[[:space:]]/}" ]]; then
  ah_starting_point_run_logged "starting-point build command" \
    ah_project_run_devshell_command bash -c \
    "export CARGO_INCREMENTAL=\"\${AH_STARTING_POINT_CARGO_INCREMENTAL:-1}\"; $BUILD_COMMAND"
  ah_project_chown_if_needed "$PROJECT_ROOT/target"
elif [[ -f flake.nix ]]; then
  echo "    AH_STARTING_POINT_BUILD_COMMAND is empty; skipping build warmup" >&2
else
  echo "    no flake.nix at $PROJECT_ROOT; skipping starting-point build command" >&2
fi

# 4. Verification.
echo ">>> [SC11 starting-point] verification" >&2
if [[ -f flake.nix && -n "${VERIFY_COMMAND//[[:space:]]/}" ]]; then
  ah_starting_point_run_logged "starting-point verify command" \
    ah_project_run_devshell_command bash -c "$VERIFY_COMMAND"
  echo "    verification: PASS" >&2
fi
if [[ -f flake.nix ]]; then
  ah_project_install_cached_devshell "$PROJECT_ROOT"
  ah_project_verify_cached_devshell_agent_clis
fi
if [[ "$MODE" == "clean" ]]; then
  ah_starting_point_require_clean_tracked_source
fi

case "$0" in
*/*) stage_action_dir=${0%/*} ;;
*) stage_action_dir=. ;;
esac
STAGE_STATE="$stage_action_dir/check.sh"
if [[ -x "$STAGE_STATE" ]]; then
  "$STAGE_STATE" record "$0"
fi
CURRENT_SHA="$(git -C "$PROJECT_ROOT" rev-parse --short HEAD)"
echo "==> [SC11 starting-point] ready at $CURRENT_SHA (mode=$MODE)" >&2
