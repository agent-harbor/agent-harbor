#!/usr/bin/env -S bash -p
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Shared idempotence check for the explicit Agent Harbor Layer-3/Layer-4
# stages. VM and Docker lowerings place check.sh, repair.sh, and verify.sh in
# one stage-owned directory. The marker binds the complete recipe-stage
# definition, the materialized action scripts, and runtime input identities so
# an ancestor image cannot reuse state from another stage configuration.

set -euo pipefail

# Keep this bootstrap byte-for-byte synchronized with both Agent Harbor
# finalizers. It cannot live in checkout-controlled project-common code because
# inherited Bash functions must be removed before any trust-boundary command or
# later shell-script executable runs. Privileged Bash prevents initial import;
# the fixed `env` re-exec also removes raw function and shell-startup entries so
# descendants cannot import them again, while preserving operational state such
# as Nix paths, interposition variables, and recipe inputs.
ah_provider_sanitize_exported_functions() {
  local env_bin=""
  local candidate environment_entry environment_name
  local -a unset_arguments=()

  for candidate in \
    /usr/bin/env \
    /bin/env \
    /run/current-system/sw/bin/env \
    /nix/var/nix/profiles/default/bin/env; do
    if [[ -f "$candidate" && -x "$candidate" ]]; then
      env_bin="$candidate"
      break
    fi
  done
  if [[ -z "$env_bin" ]]; then
    echo "trusted environment sanitization tooling is unavailable" >&2
    return 1
  fi

  while IFS= read -r environment_entry; do
    environment_name="${environment_entry%%=*}"
    case "$environment_name" in
    BASH_ENV | ENV | SHELLOPTS | BASHOPTS | CDPATH | GLOBIGNORE | BASH_FUNC_*%%)
      unset_arguments+=(-u "$environment_name")
      ;;
    esac
  done < <("$env_bin")

  if ((${#unset_arguments[@]} > 0)); then
    exec "$env_bin" "${unset_arguments[@]}" \
      "$BASH" --noprofile --norc -p "$0" "$@"
  fi
}

ah_provider_sanitize_exported_functions "$@" || exit 1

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
SOURCE_ROOT="${AH_PROJECT_SOURCE_ROOT:-${AH_HOST_SHARE_ROOT:-/mnt/workspaces}}"
ISOLATION_MODE="${AH_WORKSPACE_ISOLATION_MODE:-isolated}"
MARKER_ROOT="${AH_RECIPE_STAGE_MARKER_ROOT:-$USER_HOME/.cache/agent-harbor/recipe-stages}"
MARKER="$MARKER_ROOT/$STAGE_NAME.sha256"
BOUNDARY_COMMAND_PATH="/usr/local/sbin:/usr/local/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/sbin:/usr/bin:/sbin:/bin"
AH_COMMAND_PATH="/usr/local/bin:$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/bin:/bin"

# Resolve a real executable from the provider path without consulting Bash's
# inherited/exported function namespace.
stage_state_boundary_executable() {
  local name="$1"
  local search_path="${2:-$BOUNDARY_COMMAND_PATH}"
  local remaining="$search_path"
  local directory candidate

  while :; do
    if [[ "$remaining" == *:* ]]; then
      directory="${remaining%%:*}"
      remaining="${remaining#*:}"
    else
      directory="$remaining"
      remaining=""
    fi
    candidate="$directory/$name"
    if [[ -f "$candidate" && -x "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
    [[ -n "$remaining" ]] || return 1
  done
}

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
STAT_BIN="$(stage_state_boundary_executable stat)" || {
  echo "stat is required for recipe stage idempotence" >&2
  exit 1
}
SHA256SUM_BIN="$(stage_state_boundary_executable sha256sum)" || {
  echo "sha256sum is required for recipe stage idempotence" >&2
  exit 1
}
CAT_BIN="$(stage_state_boundary_executable cat)" || {
  echo "cat is required for recipe stage idempotence" >&2
  exit 1
}
CMP_BIN="$(stage_state_boundary_executable cmp)" || {
  echo "cmp is required for recipe stage idempotence" >&2
  exit 1
}
GIT_BIN="$(stage_state_boundary_executable git)" || {
  echo "git is required for recipe stage idempotence" >&2
  exit 1
}

require_trusted_owner_and_mode() {
  local path="$1"
  local metadata owner mode current_user
  metadata="$("$STAT_BIN" -c '%u:%a' -- "$path")" || return 1
  owner="${metadata%%:*}"
  mode="${metadata#*:}"
  current_user="$EUID"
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
  output="$("$SHA256SUM_BIN" -- "$1")" || return 1
  digest="${output%% *}"
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || return 1
  printf '%s\n' "$digest"
}

require_private_marker_root() {
  [[ -d "$MARKER_ROOT" && ! -L "$MARKER_ROOT" ]] || return 1
  [[ "$("$STAT_BIN" -c '%u:%a' -- "$MARKER_ROOT")" == "$EUID:700" ]]
}

require_private_marker() {
  local marker_contents
  [[ -f "$MARKER" && ! -L "$MARKER" ]] || return 1
  [[ "$("$STAT_BIN" -c '%u:%a:%s:%h' -- "$MARKER")" == "$EUID:600:65:1" ]] || return 1
  marker_contents="$("$CAT_BIN" -- "$MARKER")" || return 1
  [[ "$marker_contents" =~ ^[0-9a-f]{64}$ ]]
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
      "$PROJECT_ROOT/.ah-layer3-checkout-materialized" \
      /tmp/ah-vm-build/host-ah \
      /tmp/ah-vm-build/host-agentharborfs-daemon \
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
  } | "$SHA256SUM_BIN")" || return 1
  digest="${output%% *}"
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || return 1
  printf '%s\n' "$digest"
}

require_checkout_materialization_state() {
  local marker="$PROJECT_ROOT/.ah-layer3-checkout-materialized"
  local marker_version marker_identity marker_extra marker_metadata marker_size
  local project_real mount_root mount_real findmnt_bin
  [[ -f "$marker" && ! -L "$marker" ]] || return 1
  marker_version="ah-layer3-checkout-materialized/v1"
  marker_size=$((${#marker_version} + 66))
  marker_metadata="$("$STAT_BIN" -c '%u:%a:%s:%h' -- "$marker")" || return 1
  [[ "$marker_metadata" == "$EUID:600:$marker_size:1" ]] || return 1
  {
    IFS= read -r marker_version &&
      IFS= read -r marker_identity &&
      ! IFS= read -r marker_extra
  } <"$marker" || return 1
  [[ "$marker_version" == "ah-layer3-checkout-materialized/v1" ]] || return 1
  [[ "$marker_identity" =~ ^[0-9a-f]{64}$ ]] || return 1

  # This repeats the provider-delivered finalizer guard intentionally. A
  # successful idempotence check skips repair.sh, so delegating the boundary
  # decision to that script would let cached state bypass isolation. Moving
  # this into project-common would instead source checkout-controlled code.
  project_real="$(CDPATH= cd -- "$PROJECT_ROOT" && pwd -P)" || return 1
  # Device IDs cannot reveal a same-filesystem bind. Consult the kernel mount
  # table so cached state cannot hide any non-root mount ancestor.
  findmnt_bin="$(stage_state_boundary_executable findmnt)" || return 1
  mount_root="$("$findmnt_bin" --target "$project_real" --noheadings --first-only --output TARGET)" || return 1
  [[ "$mount_root" == /* ]] || return 1
  mount_real="$(CDPATH= cd -- "$mount_root" && pwd -P)" || return 1
  [[ "$project_real" != "/" ]] || return 1
  if [[ "$mount_real" == "/" ]]; then
    return 0
  fi
  case "$project_real" in
  "$mount_real" | "$mount_real"/*) ;;
  *) return 1 ;;
  esac
  return 1
}

project_roots_are_equal() {
  if [[ "$SOURCE_ROOT" == "$PROJECT_ROOT" ]]; then
    return 0
  fi
  [[ -d "$SOURCE_ROOT" && -d "$PROJECT_ROOT" ]] || return 1
  [[ "$(CDPATH= cd -- "$SOURCE_ROOT" && pwd -P)" == "$(CDPATH= cd -- "$PROJECT_ROOT" && pwd -P)" ]]
}

require_dependency_state() {
  local primed="$PROJECT_ROOT/.ah-layer3-dependencies-primed"
  local manifest="$PROJECT_ROOT/.ah-layer3-dependency-context.json"
  [[ -f "$primed" && ! -L "$primed" && -f "$manifest" && ! -L "$manifest" ]] || return 1
  [[ "$("$CAT_BIN" "$primed" 2>/dev/null || true)" == "ah-layer3-dependencies/v1" ]] || return 1
  [[ -r "$manifest" ]]
}

require_starting_point_state() {
  if [[ "$STAGE_NAME" != "agent-harbor-starting-point" ]]; then
    return 0
  fi
  if ! "$GIT_BIN" -C "$PROJECT_ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    return 1
  fi
  local expected actual
  expected="$("$GIT_BIN" -C "$PROJECT_ROOT" rev-parse "${AH_STARTING_POINT_REF:-HEAD}^{commit}")" || return 1
  actual="$("$GIT_BIN" -C "$PROJECT_ROOT" rev-parse HEAD^{commit})" || return 1
  [[ "$expected" =~ ^[0-9a-f]{40}$|^[0-9a-f]{64}$ ]] || return 1
  [[ "$actual" =~ ^[0-9a-f]{40}$|^[0-9a-f]{64}$ ]] || return 1
  [[ "$actual" == "$expected" ]] || return 1
  if [[ "${AH_STARTING_POINT_MODE:-clean}" == "clean" ]]; then
    [[ -z "$("$GIT_BIN" -C "$PROJECT_ROOT" status --short --untracked-files=no --ignore-submodules=dirty)" ]]
  fi
}

require_bootstrap_state() {
  case "$STAGE_NAME" in
  agent-harbor-linux-vm-bootstrap | agent-harbor-devcontainer-bootstrap)
    if project_roots_are_equal; then
      if [[ "$STAGE_NAME" == "agent-harbor-devcontainer-bootstrap" &&
        "$ISOLATION_MODE" == "in-place" &&
        "${AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED:-0}" != "1" ]]; then
        # Explicit in-place mode is intentionally unmanaged. Do not require or
        # infer a provider checkout marker for it.
        :
      else
        [[ "${AH_PROJECT_DEPENDENCIES_PRIMED:-0}" == "1" ]] || return 1
        [[ "${AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED:-0}" == "1" ]] || return 1
        require_checkout_materialization_state || return 1
      fi
    elif [[ "${AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED:-0}" == "1" ]]; then
      require_checkout_materialization_state || return 1
    fi
    stage_state_boundary_executable ah "$AH_COMMAND_PATH" >/dev/null || return 1
    if [[ -L /tmp/ah-vm-build/host-ah ]]; then
      return 1
    fi
    if [[ -f /tmp/ah-vm-build/host-ah ]]; then
      [[ -x /usr/local/bin/ah ]] || return 1
      "$CMP_BIN" -s -- /tmp/ah-vm-build/host-ah /usr/local/bin/ah || return 1
    fi
    if [[ -L /tmp/ah-vm-build/host-agentharborfs-daemon ]]; then
      return 1
    fi
    if [[ "$STAGE_NAME" == "agent-harbor-linux-vm-bootstrap" && -f /tmp/ah-vm-build/host-agentharborfs-daemon ]]; then
      [[ -x /usr/local/bin/agentharborfs-daemon ]] || return 1
      "$CMP_BIN" -s -- /tmp/ah-vm-build/host-agentharborfs-daemon /usr/local/bin/agentharborfs-daemon || return 1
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
  recorded_identity="$("$CAT_BIN" -- "$MARKER")" || exit 1
  [[ "$recorded_identity" == "$identity" ]] || exit 1
  require_stage_state
  ;;
record)
  if [[ -e "$MARKER_ROOT" && (! -d "$MARKER_ROOT" || -L "$MARKER_ROOT") ]]; then
    echo "recipe stage marker root is not a private directory: $MARKER_ROOT" >&2
    exit 1
  fi
  INSTALL_BIN="$(stage_state_boundary_executable install)" || {
    echo "install is required to record recipe stage state" >&2
    exit 1
  }
  MKTEMP_BIN="$(stage_state_boundary_executable mktemp)" || {
    echo "mktemp is required to record recipe stage state" >&2
    exit 1
  }
  CHMOD_BIN="$(stage_state_boundary_executable chmod)" || {
    echo "chmod is required to record recipe stage state" >&2
    exit 1
  }
  MV_BIN="$(stage_state_boundary_executable mv)" || {
    echo "mv is required to record recipe stage state" >&2
    exit 1
  }
  RM_BIN="$(stage_state_boundary_executable rm)" || {
    echo "rm is required to record recipe stage state" >&2
    exit 1
  }
  "$INSTALL_BIN" -d -m 0700 -- "$MARKER_ROOT"
  require_private_marker_root || {
    echo "recipe stage marker root is not private: $MARKER_ROOT" >&2
    exit 1
  }
  require_stage_state
  temporary="$("$MKTEMP_BIN" "$MARKER_ROOT/.${STAGE_NAME}.XXXXXX")"
  trap '"$RM_BIN" -f -- "$temporary"' EXIT
  printf '%s\n' "$identity" >"$temporary"
  "$CHMOD_BIN" 0600 "$temporary"
  "$MV_BIN" -fT -- "$temporary" "$MARKER"
  trap - EXIT
  require_private_marker || {
    echo "recorded recipe stage marker is not an exact private identity file" >&2
    exit 1
  }
  ;;
*)
  echo "unknown recipe stage-state action: $ACTION" >&2
  exit 2
  ;;
esac
