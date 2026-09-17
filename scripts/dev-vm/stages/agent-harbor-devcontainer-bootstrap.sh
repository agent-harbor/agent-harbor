#!/usr/bin/env -S bash -p
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11/SC28 in-container bootstrap for the Layer-3
# `ah-linux-agent-harbor` (a.k.a. `ah-devcontainer-agent-harbor`)
# image. Runs as the recipe-selected user (`agent` for SC28 Family
# A/B, `vscode` for the legacy hybrid), invoked by the `ah vm build`
# RecipeDriver's Docker dispatch path (see
# `crates/ah-vm-recipe/src/docker.rs`).
#
# Mirrors the substance of `scripts/dev-vm/stage2-project.sh` minus
# the macOS/FSKit-specific bits (codesign, FSKit extension build,
# pluginkit registration) and the `vm_ssh`/`vm_scp` wrappers — this
# script runs INSIDE the container, not against an SSH endpoint.
#
# Scope (intentional, SC11):
#   1. devshell warmup (`nix develop --command true`)
#   2. yarn install (test harnesses need node_modules)
#   3. build helper test binaries (subset of stage2's `just
#      build-rust-test-binaries`; the full cargo build is too heavy
#      for a single layer)
#
# Out of scope for this stage (delegated to Layer-4 starting points,
# Commit 4):
#   * full `cargo build --workspace --tests`
#   * starting-point materialization for a specific commit
#
# Expected env:
#   AH_PROJECT_SOURCE_ROOT — read-only source checkout mounted/copied
#                            by the recipe driver. Defaults to
#                            `/mnt/workspaces`.
#   AH_PROJECT_BUILD_ROOT  — writable guest-local checkout used for
#                            warmups and generated artifacts. Defaults
#                            to `$HOME/agent-harbor`.
#   AH_WORKSPACE_ISOLATION_MODE — defaults to `isolated`. Setting this
#                            to `in-place` explicitly permits equal source and
#                            build roots without claiming provider
#                            materialization. Use only for a Linux-compatible
#                            writable checkout.
#   AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED — set to `1` only by a
#                            dependency-first Layer-4 finalizer whose source
#                            and build roots both name the guest-local frozen
#                            checkout. The provider materialization marker is
#                            also required before equality is accepted.
#   AH_PROJECT_ROOT        — deprecated alias for AH_PROJECT_BUILD_ROOT.
#   AH_SKIP_DEVSHELL_WARMUP — set to "1" to skip the nix-develop
#                             warmup (useful when the operator is
#                             iterating on the bootstrap stage
#                             itself).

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

USER_HOME="${HOME:-}"
if [[ -z "$USER_HOME" ]]; then
  USER_HOME="$(cd ~ && pwd)"
fi
BASE_FLAVOR="${AH_BASE_FLAVOR:-${AH_FLAVOR:-nixos}}"
NIX_REQUIRED=1
if [[ "$BASE_FLAVOR" == "ubuntu" ]]; then
  NIX_REQUIRED=0
fi

export PATH="/usr/local/bin:$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/nix/var/nix/profiles/default/bin:/run/wrappers/bin:/run/current-system/sw/bin:/bin:/usr/bin:$PATH"
export NIX_CONFIG="${NIX_CONFIG:-experimental-features = nix-command flakes}"
SOURCE_ROOT="${AH_PROJECT_SOURCE_ROOT:-${AH_HOST_SHARE_ROOT:-/mnt/workspaces}}"
PROJECT_ROOT="${AH_PROJECT_BUILD_ROOT:-${AH_PROJECT_ROOT:-$USER_HOME/agent-harbor}}"
SOURCE_TARGET_ROOT="${CARGO_TARGET_DIR:-$SOURCE_ROOT/target}"
ISOLATION_MODE="${AH_WORKSPACE_ISOLATION_MODE:-isolated}"
DEPENDENCIES_PRIMED="${AH_PROJECT_DEPENDENCIES_PRIMED:-0}"
FROZEN_CHECKOUT_MATERIALIZED="${AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED:-0}"
BOUNDARY_COMMAND_PATH="/usr/local/sbin:/usr/local/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/sbin:/usr/bin:/sbin:/bin"
AH_COMMAND_PATH="/usr/local/bin:$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/bin:/bin"
COMMON="$SOURCE_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh"

# Resolve only executable filesystem entries under the provider's fixed path.
# A PATH-scoped `command -v` is insufficient because Bash reports inherited
# functions before executables, and invoking the returned bare name would then
# execute project-controlled function code.
ah_devcontainer_boundary_executable() {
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

ah_devcontainer_project_roots_are_equal() {
  if [[ "$SOURCE_ROOT" == "$PROJECT_ROOT" ]]; then
    return 0
  fi
  [[ -d "$SOURCE_ROOT" && -d "$PROJECT_ROOT" ]] || return 1
  [[ "$(cd "$SOURCE_ROOT" && pwd -P)" == "$(cd "$PROJECT_ROOT" && pwd -P)" ]]
}

# This guard intentionally remains local to the provider-delivered stage
# action and runs before COMMON is sourced. Sharing it through the checkout's
# project-common helper would move the isolation decision behind
# project-controlled code. It may be deduplicated only into another
# provider-delivered, ownership-validated action that is available here first.
ah_devcontainer_require_materialized_checkout() {
  if [[ "$DEPENDENCIES_PRIMED" != "1" || "$FROZEN_CHECKOUT_MATERIALIZED" != "1" ]]; then
    echo "dependency-first Layer-4 checkout flags are absent"
    return 1
  fi

  local marker="$PROJECT_ROOT/.ah-layer3-checkout-materialized"
  local marker_version marker_identity marker_extra marker_metadata marker_size stat_bin findmnt_bin
  if [[ ! -f "$marker" || -L "$marker" ]]; then
    echo "frozen-checkout materialization marker is missing or unsafe"
    return 1
  fi
  stat_bin="$(ah_devcontainer_boundary_executable stat)" || {
    echo "trusted mount-boundary inspection tooling is unavailable"
    return 1
  }
  findmnt_bin="$(ah_devcontainer_boundary_executable findmnt)" || {
    echo "trusted mount-boundary inspection tooling is unavailable"
    return 1
  }
  marker_version="ah-layer3-checkout-materialized/v1"
  marker_size=$((${#marker_version} + 66))
  marker_metadata="$("$stat_bin" -c '%u:%a:%s:%h' -- "$marker" 2>/dev/null)" || {
    echo "frozen-checkout materialization marker metadata is unreadable"
    return 1
  }
  if [[ "$marker_metadata" != "$EUID:600:$marker_size:1" ]]; then
    echo "frozen-checkout materialization marker owner, mode, size, or link count is unsafe"
    return 1
  fi
  if ! {
    IFS= read -r marker_version &&
      IFS= read -r marker_identity &&
      ! IFS= read -r marker_extra
  } <"$marker"; then
    echo "frozen-checkout materialization marker is unreadable or not newline-terminated"
    return 1
  fi
  if [[ "$marker_version" != "ah-layer3-checkout-materialized/v1" ]] ||
    [[ ! "$marker_identity" =~ ^[0-9a-f]{64}$ ]]; then
    echo "frozen-checkout materialization marker is invalid"
    return 1
  fi
  # The identity is deliberately not treated as an authentication token: no
  # second dynamic value available to this stage is more trusted than the
  # provider marker itself. Its bytes invalidate stage-state reuse; isolation
  # is established by the explicit dependency-first recipe flag, reserved
  # provider publication, and the mount-boundary check together.

  local project_real mount_root mount_real
  project_real="$(CDPATH= cd -- "$PROJECT_ROOT" && pwd -P)" || {
    echo "project root cannot be canonicalized"
    return 1
  }
  # `stat -c %m` infers boundaries from device IDs and misses bind mounts
  # whose source is on the same filesystem. findmnt reads the kernel mount
  # table, so the deepest bind/virtiofs/filesystem mount containing the
  # checkout remains visible even when PROJECT_ROOT is nested below it.
  mount_root="$("$findmnt_bin" --target "$project_real" --noheadings --first-only --output TARGET 2>/dev/null)" || {
    echo "source/build root mount boundary cannot be inspected"
    return 1
  }
  if [[ "$mount_root" != /* ]]; then
    echo "source/build root mount boundary is not absolute"
    return 1
  fi
  mount_real="$(CDPATH= cd -- "$mount_root" && pwd -P)" || {
    echo "source/build root mount boundary cannot be canonicalized"
    return 1
  }
  if [[ "$project_real" == "/" ]]; then
    echo "source/build root is the guest root mount point"
    return 1
  fi
  if [[ "$mount_real" == "/" ]]; then
    return 0
  fi
  case "$project_real" in
  "$mount_real" | "$mount_real"/*)
    echo "source/build root is on a non-root mounted filesystem at $mount_real"
    return 1
    ;;
  *)
    echo "source/build root mount boundary is inconsistent with its canonical path"
    return 1
    ;;
  esac
}

if ah_devcontainer_project_roots_are_equal; then
  equal_root_rejection="dependency-first Layer-4 checkout flags are absent"
  if [[ "$FROZEN_CHECKOUT_MATERIALIZED" == "1" ]]; then
    if equal_root_rejection="$(ah_devcontainer_require_materialized_checkout)"; then
      equal_root_rejection=""
    fi
  elif [[ "$ISOLATION_MODE" == "in-place" ]]; then
    # This is the legacy explicit write-through mode. It deliberately neither
    # requires nor claims a provider-materialized frozen checkout.
    equal_root_rejection=""
  fi
  if [[ -n "$equal_root_rejection" ]]; then
    echo "FAIL: devcontainer project build root may equal the source root only with AH_WORKSPACE_ISOLATION_MODE=in-place or for a guest-local dependency-first Layer-4 checkout" >&2
    echo "      source/build root: $PROJECT_ROOT" >&2
    echo "      reason: $equal_root_rejection" >&2
    exit 2
  fi
fi

id_bin="$(ah_devcontainer_boundary_executable id)" || {
  echo "FAIL: trusted user identity tooling is unavailable" >&2
  exit 2
}
USER_NAME="$("$id_bin" -un)" || {
  echo "FAIL: current guest user identity cannot be resolved" >&2
  exit 2
}
if [[ ! "$USER_NAME" =~ ^[A-Za-z_][A-Za-z0-9_.-]*\$?$ || ${#USER_NAME} -gt 256 ]]; then
  echo "FAIL: current guest user identity is malformed" >&2
  exit 2
fi
AH_BIN="$(ah_devcontainer_boundary_executable ah "$AH_COMMAND_PATH")" || {
  echo "FAIL: provider-installed 'ah' executable is unavailable" >&2
  exit 3
}

if [[ ! -r "$COMMON" ]]; then
  echo "FAIL: shared project bootstrap component missing at '$COMMON'" >&2
  exit 2
fi
# shellcheck source=scripts/dev-vm/stages/agent-harbor-project-common.sh
source "$COMMON"

echo "==> [SC28 bootstrap] starting on $(hostname) as $USER_NAME" >&2
echo "    base flavor:  $BASE_FLAVOR" >&2
echo "    source root:  $SOURCE_ROOT" >&2
echo "    project root: $PROJECT_ROOT" >&2

if [[ "$DEPENDENCIES_PRIMED" == "1" && "$FROZEN_CHECKOUT_MATERIALIZED" == "1" ]]; then
  # The checkout carrier already installed the exact frozen source after the
  # dependency-only layer. Fetching from SOURCE_ROOT when both paths name that
  # checkout would reset the Layer-4 staged/unstaged state in place.
  ah_project_verify_source_root "$PROJECT_ROOT"
  if [[ ! -e "$PROJECT_ROOT/platform/.git" ]]; then
    echo "FAIL: platform submodule is not available at '$PROJECT_ROOT/platform'" >&2
    exit 2
  fi
else
  ah_project_checkout_from_source "$SOURCE_ROOT" "$PROJECT_ROOT" 1
fi
cd "$PROJECT_ROOT"
if [[ "$DEPENDENCIES_PRIMED" == "1" ]] &&
  [[ "$(cat .ah-layer3-dependencies-primed 2>/dev/null || true)" != "ah-layer3-dependencies/v1" ]]; then
  echo "FAIL: dependency-first Layer-3 marker is missing or invalid" >&2
  exit 2
fi

ah_devcontainer_ensure_group_member() {
  local group="$1"
  local user="$2"
  local name passwd gid members tmp updated=0 found=0

  if [[ ! -r /etc/group ]] || ! ah_project_can_sudo; then
    return 0
  fi

  tmp="$(mktemp)"
  while IFS=: read -r name passwd gid members || [[ -n "$name" ]]; do
    if [[ "$name" == "$group" ]]; then
      found=1
      case ",$members," in
      *,"$user",*) ;;
      *)
        if [[ -z "$members" ]]; then
          members="$user"
        else
          members="$members,$user"
        fi
        updated=1
        ;;
      esac
    fi
    printf '%s:%s:%s:%s\n' "$name" "$passwd" "$gid" "$members"
  done </etc/group >"$tmp"

  if [[ "$found" != "1" ]]; then
    rm -f "$tmp"
    echo "WARN: group '$group' is missing; enrollment daemon may fail secure socket setup" >&2
    return 0
  fi

  if [[ "$updated" != "1" ]]; then
    rm -f "$tmp"
    return 0
  fi

  echo ">>> adding $user to $group for enrollment-daemon socket ownership" >&2
  sudo -n install -m 0644 "$tmp" /etc/group
  rm -f "$tmp"
}

if "$id_bin" ah-enroll >/dev/null 2>&1; then
  ah_devcontainer_ensure_group_member ah-enroll-admin ah-enroll
  ah_devcontainer_ensure_group_member ah-enroll-client ah-enroll
fi

# 1. Sanity-check that the agentic toolchain inherited from
# Layer-2.5 is available.
echo "    ah:     $AH_BIN" >&2
"$AH_BIN" --version >&2

# Keep the project devcontainer's control-plane binary in lockstep with
# the host checkout used to build the image. The Layer-2 base carries the
# released `ah`, but dogfood review sessions often exercise protocol changes
# in the local branch before the next base image exists.
HOST_AH="${AH_HOST_AH_BINARY:-$SOURCE_TARGET_ROOT/debug/ah}"
if [[ ! -x "$HOST_AH" && -x /tmp/ah-vm-build/host-ah ]]; then
  HOST_AH=/tmp/ah-vm-build/host-ah
fi
if [[ -x "$HOST_AH" ]]; then
  BAKED_AH_VER="$("$AH_BIN" --version 2>/dev/null || echo unknown)"
  echo ">>> installing host build of ah from $HOST_AH (baked was: $BAKED_AH_VER)" >&2
  sudo -n install -d -m 0755 /usr/local/bin
  sudo -n install -m 0755 "$HOST_AH" /usr/local/bin/ah
  hash -r 2>/dev/null || true
  AH_BIN=/usr/local/bin/ah
  [[ -f "$AH_BIN" && -x "$AH_BIN" ]] || {
    echo "FAIL: host ah override was not installed as an executable regular file" >&2
    exit 3
  }
  if [[ -d /etc/sudoers.d ]]; then
    sudo -n install -m 0755 -d /etc/sudoers.d
    {
      echo 'Defaults:ah-enroll env_keep += "NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE PATH PWD AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTHARBORFS_INTERPOSE_SOCKET AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"'
      echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *'
    } | sudo -n tee /etc/sudoers.d/ah-enroll-local-ah >/dev/null
    sudo -n chmod 0440 /etc/sudoers.d/ah-enroll-local-ah
  fi
  echo "    ah:     $AH_BIN (after host override)" >&2
  "$AH_BIN" --version >&2
else
  echo "WARN: host-side target/debug/ah missing; keeping base-image binary" >&2
fi
ah_project_install_agentharborfs_interpose_shim "$SOURCE_ROOT"

if [[ "$NIX_REQUIRED" == "1" ]]; then
  if ! command -v nix >/dev/null 2>&1; then
    echo "FAIL: '$BASE_FLAVOR' flavor requires nix on PATH" >&2
    exit 4
  fi

  # Source whichever Nix profile exists so subsequent commands see
  # the same PATH and SSL settings as a login shell.
  ah_project_source_nix_profiles "$USER_HOME" || true

  echo "    nix:    $(command -v nix) ($(nix --version 2>&1 | head -1))" >&2
else
  echo "    nix:    intentionally absent for ubuntu flavor" >&2
fi

# 3. Substituter wiring — same as the host-side stage2-project.sh
# step that hooks the host's /nix/store as a read-only substituter.
if [[ -x "$USER_HOME/.local/bin/setup-nix-substituters" ]]; then
  "$USER_HOME/.local/bin/setup-nix-substituters"
fi

# 4. Devshell warmup — primes nix develop's closure into the
# container's nix store. Heaviest step on a cold cache.
if [[ "$NIX_REQUIRED" == "1" && "$DEPENDENCIES_PRIMED" != "1" && "${AH_SKIP_DEVSHELL_WARMUP:-0}" != "1" ]]; then
  echo ">>> warming nix develop (heavy on cold cache)..." >&2
  if [[ -f flake.nix ]]; then
    ah_project_warm_nix_develop "$PROJECT_ROOT"
    ah_project_install_cached_devshell "$PROJECT_ROOT"
    ah_project_verify_cached_devshell_agent_clis
  else
    echo "FAIL: no flake.nix at $PROJECT_ROOT" >&2
    exit 5
  fi
fi
if [[ "$NIX_REQUIRED" == "1" && "$DEPENDENCIES_PRIMED" == "1" ]]; then
  ah_project_verify_cached_devshell_agent_clis
fi

# 5. yarn install — same rationale as stage2-project.sh § 2.7:
# without this every ide-e2e-harness::* test fails for "Couldn't
# find the node_modules state file".
if [[ -f package.json && -f yarn.lock && "$DEPENDENCIES_PRIMED" != "1" ]]; then
  ah_project_yarn_install "$PROJECT_ROOT" "$NIX_REQUIRED"
fi

# 6. Verification probe.
echo ">>> [SC28 bootstrap] verification" >&2
if [[ "$NIX_REQUIRED" == "1" ]]; then
  # The development environment must provide a usable command surface.
  ah_project_run_devshell_command true >/dev/null
  echo "    development environment: usable" >&2
  ah_project_verify_devshell_agent_clis
fi
if [[ -f package.json && -f yarn.lock ]]; then
  if [[ ! -f node_modules/.yarn-state.yml ]]; then
    echo "FAIL: node_modules/.yarn-state.yml missing after yarn install" >&2
    exit 7
  fi
  echo "    node_modules: populated" >&2
fi

case "$0" in
*/*) stage_action_dir=${0%/*} ;;
*) stage_action_dir=. ;;
esac
STAGE_STATE="$stage_action_dir/check.sh"
if [[ -x "$STAGE_STATE" ]]; then
  "$STAGE_STATE" record "$0"
fi
echo "==> [SC28 bootstrap] done." >&2
