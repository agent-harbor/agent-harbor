#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Shared idempotence check for the explicit Agent Harbor Layer-3/Layer-4
# stages. VM and Docker lowerings place check.sh, repair.sh, and verify.sh in
# one stage-owned directory. The marker binds the complete recipe-stage
# definition, the materialized action scripts, and runtime input identities so
# an ancestor image cannot reuse state from another stage configuration.

set -euo pipefail

ACTION="${1:-check}"
case "$0" in
*/*) action_dir=${0%/*} ;;
*) action_dir=. ;;
esac
if [[ -L "$action_dir" ]]; then
  echo "recipe stage action directory must not be a symbolic link: $action_dir" >&2
  exit 1
fi
ACTION_DIR="$(CDPATH= cd -- "$action_dir" && pwd -P)"
CHECK_SCRIPT="$ACTION_DIR/check.sh"
REPAIR_SCRIPT="${2:-$ACTION_DIR/repair.sh}"
VERIFY_SCRIPT="$ACTION_DIR/verify.sh"
STAGE_NAME="${AH_RECIPE_STAGE_NAME:?AH_RECIPE_STAGE_NAME is required}"
STAGE_DEFINITION="${AH_RECIPE_STAGE_DEFINITION_SHA256:?AH_RECIPE_STAGE_DEFINITION_SHA256 is required}"
USER_HOME="${HOME:-}"
if [[ -z "$USER_HOME" ]]; then
  USER_HOME="$(cd ~ && pwd)"
fi
PROJECT_ROOT="${AH_PROJECT_BUILD_ROOT:-${AH_PROJECT_ROOT:-$USER_HOME/agent-harbor}}"
MARKER_ROOT="${AH_RECIPE_STAGE_MARKER_ROOT:-$USER_HOME/.cache/agent-harbor/recipe-stages}"
MARKER="$MARKER_ROOT/$STAGE_NAME.sha256"

if [[ ! "$STAGE_NAME" =~ ^[a-z][a-z0-9-]*$ ]]; then
  echo "invalid recipe stage name: $STAGE_NAME" >&2
  exit 1
fi
if [[ ! "$STAGE_DEFINITION" =~ ^[0-9a-f]{64}$ ]]; then
  echo "invalid recipe stage definition identity" >&2
  exit 1
fi
if [[ "$REPAIR_SCRIPT" != "$ACTION_DIR/repair.sh" ]]; then
  echo "stage repair script is outside its stage-owned action directory: $REPAIR_SCRIPT" >&2
  exit 1
fi
if ! command -v sha256sum >/dev/null 2>&1; then
  echo "sha256sum is required for recipe stage idempotence" >&2
  exit 1
fi
if ! command -v stat >/dev/null 2>&1; then
  echo "stat is required for recipe stage idempotence" >&2
  exit 1
fi

require_trusted_owner_and_mode() {
  local path="$1"
  local metadata owner mode current_user
  metadata="$(stat -c '%u:%a' -- "$path")" || return 1
  owner="${metadata%%:*}"
  mode="${metadata#*:}"
  current_user="$(id -u)"
  [[ "$owner" == "0" || "$owner" == "$current_user" ]] || return 1
  [[ "$mode" =~ ^[0-7]{3,4}$ ]] || return 1
  (((8#$mode & 0022) == 0))
}

require_trusted_action_directory() {
  [[ -d "$ACTION_DIR" && ! -L "$ACTION_DIR" ]] || return 1
  require_trusted_owner_and_mode "$ACTION_DIR"
}

require_trusted_action_script() {
  local script="$1"
  [[ -f "$script" && ! -L "$script" ]] || return 1
  require_trusted_owner_and_mode "$script"
}

require_trusted_action_directory || {
  echo "recipe stage action directory is not trusted: $ACTION_DIR" >&2
  exit 1
}
for action_script in "$CHECK_SCRIPT" "$REPAIR_SCRIPT" "$VERIFY_SCRIPT"; do
  require_trusted_action_script "$action_script" || {
    echo "recipe stage action script is not trusted: $action_script" >&2
    exit 1
  }
done

sha256_file() {
  local output digest
  output="$(sha256sum -- "$1")" || return 1
  digest="${output%% *}"
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || return 1
  printf '%s\n' "$digest"
}

require_private_marker_root() {
  [[ -d "$MARKER_ROOT" && ! -L "$MARKER_ROOT" ]] || return 1
  [[ "$(stat -c '%u:%a' -- "$MARKER_ROOT")" == "$(id -u):700" ]]
}

require_private_marker() {
  [[ -f "$MARKER" && ! -L "$MARKER" ]] || return 1
  [[ "$(stat -c '%u:%a' -- "$MARKER")" == "$(id -u):600" ]]
}

stage_identity() {
  local output digest input
  output="$({
    printf 'ah-recipe-stage-state/v2\0%s\0%s\0' "$STAGE_NAME" "$STAGE_DEFINITION"
    printf 'check='
    sha256_file "$CHECK_SCRIPT"
    printf 'repair='
    sha256_file "$REPAIR_SCRIPT"
    printf 'verify='
    sha256_file "$VERIFY_SCRIPT"
    for input in \
      "$PROJECT_ROOT/.ah-layer3-dependency-context.json" \
      /tmp/ah-vm-build/host-ah \
      /tmp/ah-vm-build/host-agentfs-daemon \
      "${AH_WORKSPACE_DELTA_FILE:-/tmp/ah-vm-build/workspace-delta/dirty.json}"; do
      if [[ -L "$input" ]]; then
        echo "recipe stage identity input must not be a symbolic link: $input" >&2
        return 1
      fi
      if [[ -f "$input" ]]; then
        printf 'input=%s\0' "$input"
        sha256_file "$input"
      else
        printf 'input=%s\0missing\0' "$input"
      fi
    done
  } | sha256sum)" || return 1
  digest="${output%% *}"
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || return 1
  printf '%s\n' "$digest"
}

require_dependency_state() {
  local primed="$PROJECT_ROOT/.ah-layer3-dependencies-primed"
  local manifest="$PROJECT_ROOT/.ah-layer3-dependency-context.json"
  [[ -f "$primed" && ! -L "$primed" && -f "$manifest" && ! -L "$manifest" ]] || return 1
  [[ "$(cat "$primed" 2>/dev/null || true)" == "ah-layer3-dependencies/v1" ]] || return 1
  [[ -r "$manifest" ]]
}

require_starting_point_state() {
  if [[ "$STAGE_NAME" != "agent-harbor-starting-point" ]]; then
    return 0
  fi
  if ! git -C "$PROJECT_ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    return 1
  fi
  local expected actual
  expected="$(git -C "$PROJECT_ROOT" rev-parse "${AH_STARTING_POINT_REF:-HEAD}^{commit}")" || return 1
  actual="$(git -C "$PROJECT_ROOT" rev-parse HEAD^{commit})" || return 1
  [[ "$actual" == "$expected" ]] || return 1
  if [[ "${AH_STARTING_POINT_MODE:-clean}" == "clean" ]]; then
    [[ -z "$(git -C "$PROJECT_ROOT" status --short --untracked-files=no --ignore-submodules=dirty)" ]]
  fi
}

require_bootstrap_state() {
  case "$STAGE_NAME" in
  agent-harbor-linux-vm-bootstrap | agent-harbor-devcontainer-bootstrap)
    command -v ah >/dev/null 2>&1 || return 1
    if [[ -L /tmp/ah-vm-build/host-ah ]]; then
      return 1
    fi
    if [[ -f /tmp/ah-vm-build/host-ah ]]; then
      [[ -x /usr/local/bin/ah ]] || return 1
      cmp -s -- /tmp/ah-vm-build/host-ah /usr/local/bin/ah || return 1
    fi
    if [[ -L /tmp/ah-vm-build/host-agentfs-daemon ]]; then
      return 1
    fi
    if [[ "$STAGE_NAME" == "agent-harbor-linux-vm-bootstrap" && -f /tmp/ah-vm-build/host-agentfs-daemon ]]; then
      [[ -x /usr/local/bin/agentfs-daemon ]] || return 1
      cmp -s -- /tmp/ah-vm-build/host-agentfs-daemon /usr/local/bin/agentfs-daemon || return 1
    fi
    ;;
  esac
}

require_stage_state() {
  case "$STAGE_NAME" in
  agent-harbor-dependency-warmup) require_dependency_state ;;
  agent-harbor-starting-point) require_starting_point_state ;;
  agent-harbor-linux-vm-bootstrap | agent-harbor-devcontainer-bootstrap)
    require_bootstrap_state
    ;;
  *)
    echo "unsupported recipe stage-state name: $STAGE_NAME" >&2
    return 1
    ;;
  esac
}

identity="$(stage_identity)"
case "$ACTION" in
check | verify)
  require_private_marker_root || exit 1
  require_private_marker || exit 1
  recorded_identity="$(cat -- "$MARKER")" || exit 1
  [[ "$recorded_identity" == "$identity" ]] || exit 1
  require_stage_state
  ;;
record)
  if [[ -e "$MARKER_ROOT" && (! -d "$MARKER_ROOT" || -L "$MARKER_ROOT") ]]; then
    echo "recipe stage marker root is not a private directory: $MARKER_ROOT" >&2
    exit 1
  fi
  install -d -m 0700 -- "$MARKER_ROOT"
  require_private_marker_root || {
    echo "recipe stage marker root is not private: $MARKER_ROOT" >&2
    exit 1
  }
  require_stage_state
  temporary="$(mktemp "$MARKER_ROOT/.${STAGE_NAME}.XXXXXX")"
  trap 'rm -f "$temporary"' EXIT
  printf '%s\n' "$identity" >"$temporary"
  chmod 0600 "$temporary"
  mv -f -- "$temporary" "$MARKER"
  trap - EXIT
  ;;
*)
  echo "unknown recipe stage-state action: $ACTION" >&2
  exit 2
  ;;
esac
