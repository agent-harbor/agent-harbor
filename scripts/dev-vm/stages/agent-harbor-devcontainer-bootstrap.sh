#!/usr/bin/env bash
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
#                            to `in-place` is the only way to allow
#                            AH_PROJECT_BUILD_ROOT == AH_PROJECT_SOURCE_ROOT.
#   AH_PROJECT_ROOT        — deprecated alias for AH_PROJECT_BUILD_ROOT.
#   AH_SKIP_DEVSHELL_WARMUP — set to "1" to skip the nix-develop
#                             warmup (useful when the operator is
#                             iterating on the bootstrap stage
#                             itself).

set -euo pipefail

USER_NAME="$(id -un)"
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
COMMON="$SOURCE_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh"

if [[ "$PROJECT_ROOT" == "$SOURCE_ROOT" && "$ISOLATION_MODE" != "in-place" ]]; then
  echo "FAIL: AH_PROJECT_BUILD_ROOT must not equal AH_PROJECT_SOURCE_ROOT unless AH_WORKSPACE_ISOLATION_MODE=in-place" >&2
  echo "      source/build root: $PROJECT_ROOT" >&2
  exit 2
fi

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

ah_project_checkout_from_source "$SOURCE_ROOT" "$PROJECT_ROOT" 1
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

if id ah-enroll >/dev/null 2>&1; then
  ah_devcontainer_ensure_group_member ah-enroll-admin ah-enroll
  ah_devcontainer_ensure_group_member ah-enroll-client ah-enroll
fi

# 1. Sanity-check that the agentic toolchain inherited from
# Layer-2.5 is available.
if ! command -v ah >/dev/null 2>&1; then
  echo "FAIL: 'ah' not on PATH; Layer-2.5 must ship it" >&2
  exit 3
fi
echo "    ah:     $(command -v ah || echo '(missing)')" >&2
ah --version >&2

# Keep the project devcontainer's control-plane binary in lockstep with
# the host checkout used to build the image. The Layer-2 base carries the
# released `ah`, but dogfood review sessions often exercise protocol changes
# in the local branch before the next base image exists.
HOST_AH="${AH_HOST_AH_BINARY:-$SOURCE_TARGET_ROOT/debug/ah}"
if [[ ! -x "$HOST_AH" && -x /tmp/ah-vm-build/host-ah ]]; then
  HOST_AH=/tmp/ah-vm-build/host-ah
fi
if [[ -x "$HOST_AH" ]]; then
  BAKED_AH_VER="$(ah --version 2>/dev/null || echo unknown)"
  echo ">>> installing host build of ah from $HOST_AH (baked was: $BAKED_AH_VER)" >&2
  sudo -n install -d -m 0755 /usr/local/bin
  sudo -n install -m 0755 "$HOST_AH" /usr/local/bin/ah
  hash -r 2>/dev/null || true
  if [[ -d /etc/sudoers.d ]]; then
    sudo -n install -m 0755 -d /etc/sudoers.d
    {
      echo 'Defaults:ah-enroll env_keep += "NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE PATH PWD AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTFS_INTERPOSE_SOCKET AGENTFS_INTERPOSE_EXE AGENTFS_INTERPOSE_RUNTIME_DIR AGENTFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"'
      echo 'ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *'
    } | sudo -n tee /etc/sudoers.d/ah-enroll-local-ah >/dev/null
    sudo -n chmod 0440 /etc/sudoers.d/ah-enroll-local-ah
  fi
  echo "    ah:     $(command -v ah) (after host override)" >&2
  ah --version >&2
else
  echo "WARN: host-side target/debug/ah missing; keeping base-image binary" >&2
fi
ah_project_install_agentfs_interpose_shim "$SOURCE_ROOT"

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
