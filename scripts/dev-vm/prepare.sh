#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Orchestrator for the Docker-style layered VM-prep pipeline.
#
# Walks Stages 1-3, resuming from the deepest cached snapshot. See
# `ah-lib/skills/Onboard-Project-VM.md` for the framework + design.
#
# Usage:
#   ./scripts/dev-vm/prepare.sh [--vm-name NAME] [--stage STAGE]
#                               [--clean | --dirty] [--no-cache]
#                               [--rebuild-from STAGE]
#
# --stage   How far to go: toolchain | project | starting-point (default)
# --clean   Stage 3 from a clean HEAD; this is the default
# --dirty   Stage 3 from an already-applied ah-workspace-delta state
# --no-cache  Ignore existing snapshots; redo every stage
# --rebuild-from STAGE  Invalidate this stage + all downstream
#
# Outputs:
#   At end: WORK_VM is left running with IP printed to stdout.
#   To stop: tart stop <WORK_VM>
#   To re-enter: ssh -i ~/.ssh/ah-test-vm admin@<IP>

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
export REPO_ROOT
# shellcheck source=lib/tart.sh
source "$SCRIPT_DIR/lib/tart.sh"
# shellcheck source=lib/vm-exec.sh
source "$SCRIPT_DIR/lib/vm-exec.sh"
# shellcheck source=lib/cache-key.sh
source "$SCRIPT_DIR/lib/cache-key.sh"

# ── Defaults / args ─────────────────────────────────────────────────────
WORK_VM="ah-test-runner-macos"
TARGET_STAGE="starting-point"
DIRTY_MODE="clean"
NO_CACHE=0
REBUILD_FROM=""

while [[ $# -gt 0 ]]; do
  case "$1" in
  --vm-name)
    WORK_VM="$2"
    shift 2
    ;;
  --stage)
    TARGET_STAGE="$2"
    shift 2
    ;;
  --clean)
    DIRTY_MODE="clean"
    shift
    ;;
  --dirty)
    DIRTY_MODE="dirty"
    shift
    ;;
  --no-cache)
    NO_CACHE=1
    shift
    ;;
  --rebuild-from)
    REBUILD_FROM="$2"
    shift 2
    ;;
  -h | --help)
    sed -n '6,28p' "$0"
    exit 0
    ;;
  *)
    echo "unknown arg: $1" >&2
    exit 2
    ;;
  esac
done

# Read the operator's per-machine cert config. We can't `source` it
# because `just user-setup` writes the values unquoted (so spaces and
# parentheses inside values trip bash). Parse line-by-line instead:
# only extract KEY=value lines and export them, treating everything
# after the first `=` as the value verbatim.
if [[ -f "$HOME/.config/agent-harbor-dev/env" ]]; then
  while IFS='=' read -r key value; do
    # Skip blanks and comment lines
    [[ -z "$key" || "$key" =~ ^[[:space:]]*# ]] && continue
    # Strip any trailing comment on the value line
    value="${value%%#*}"
    # Strip surrounding whitespace
    key="${key//[[:space:]]/}"
    value="${value%"${value##*[![:space:]]}"}"
    # Only export known-needed vars (defensive; the file can hold secrets too)
    case "$key" in
    CODESIGN_IDENTITY | CSC_NAME | APPLE_PROVISIONING_PROFILE | APPLE_DEVELOPMENT_TEAM)
      export "$key=$value"
      ;;
    esac
  done <"$HOME/.config/agent-harbor-dev/env"
fi

if [[ -z "${CODESIGN_IDENTITY:-}" ]]; then
  echo "error: CODESIGN_IDENTITY not set." >&2
  echo "       Run 'just user-setup' first, or set it in ~/.config/agent-harbor-dev/env." >&2
  exit 1
fi

# Tart base must already exist (shipped by AH or pulled from ghcr.io).
if ! tart_vm_exists "$TART_BASE_IMAGE"; then
  echo ">>> Base image '$TART_BASE_IMAGE' not present; pulling..." >&2
  tart pull "ghcr.io/agent-harbor/macos-tahoe:latest" || {
    echo "error: could not pull ghcr.io/agent-harbor/macos-tahoe:latest" >&2
    echo "       Build it via metacraft/ah-vm-image-templates first." >&2
    exit 1
  }
fi

SNAP1=$(snapshot_name_stage1)
SNAP2=$(snapshot_name_stage2)
SNAP3=$(snapshot_name_stage3 "$DIRTY_MODE")

echo "==> Cache keys:" >&2
echo "    Stage 1 (toolchain) : $SNAP1" >&2
echo "    Stage 2 (project)   : $SNAP2" >&2
echo "    Stage 3 (start.pt)  : $SNAP3" >&2
echo "    Target stage        : $TARGET_STAGE" >&2
echo "    Working VM          : $WORK_VM" >&2

invalidate_from() {
  local stage="$1"
  case "$stage" in
  toolchain) NO_CACHE=1 ;;
  project)
    tart_vm_exists "$SNAP2" && tart delete "$SNAP2"
    tart_vm_exists "$SNAP3" && tart delete "$SNAP3"
    ;;
  starting-point) tart_vm_exists "$SNAP3" && tart delete "$SNAP3" ;;
  esac
}
[[ -n "$REBUILD_FROM" ]] && invalidate_from "$REBUILD_FROM"

stage_above() {
  case "$1" in
  none) echo "toolchain" ;;
  toolchain) echo "project" ;;
  project) echo "starting-point" ;;
  starting-point) echo "done" ;;
  esac
}

stage_in_scope() {
  local stage="$1"
  case "$TARGET_STAGE" in
  toolchain) [[ "$stage" == "toolchain" ]] ;;
  project) [[ "$stage" == "toolchain" || "$stage" == "project" ]] ;;
  starting-point) true ;;
  *)
    echo "unknown TARGET_STAGE: $TARGET_STAGE" >&2
    return 2
    ;;
  esac
}

# ── Resume-from-deepest-cached-snapshot ─────────────────────────────────
# Try each stage's snapshot from deepest first.
START_FROM="none"
SOURCE_SNAP=""
if [[ "$NO_CACHE" -eq 0 ]]; then
  if [[ "$TARGET_STAGE" == "starting-point" ]] && tart_vm_exists "$SNAP3"; then
    START_FROM="starting-point"
    SOURCE_SNAP="$SNAP3"
  elif [[ "$TARGET_STAGE" != "toolchain" ]] && tart_vm_exists "$SNAP2"; then
    START_FROM="project"
    SOURCE_SNAP="$SNAP2"
  elif tart_vm_exists "$SNAP1"; then
    START_FROM="toolchain"
    SOURCE_SNAP="$SNAP1"
  fi
fi

# ── Prepare WORK_VM from the source ─────────────────────────────────────
if tart_vm_exists "$WORK_VM"; then
  echo ">>> WORK_VM '$WORK_VM' exists; deleting (we always clone from a snapshot)" >&2
  tart_stop_vm "$WORK_VM"
  tart delete "$WORK_VM"
fi
if [[ -n "$SOURCE_SNAP" ]]; then
  echo ">>> Cache hit: resuming from '$SOURCE_SNAP' (stage above $START_FROM)" >&2
  tart clone "$SOURCE_SNAP" "$WORK_VM"
else
  echo ">>> No cache hit; cloning from base '$TART_BASE_IMAGE'" >&2
  tart clone "$TART_BASE_IMAGE" "$WORK_VM"
  tart_set_resources "$WORK_VM"
fi

# ── Start the VM ────────────────────────────────────────────────────────
PID_FILE=$(mktemp)
trap '[[ -f "$PID_FILE" ]] && rm -f "$PID_FILE"' EXIT
tart_run_vm_bg "$WORK_VM" "$PID_FILE"
IP=$(tart_wait_for_ip "$WORK_VM")
# When starting from a cached snapshot, the SSH key is already in the
# image. When starting from the base image, we have to bootstrap the
# key via tart-guest-agent before SSH-with-key works.
if [[ -z "$SOURCE_SNAP" ]]; then
  tart_wait_for_ready "$WORK_VM"
  tart_install_ssh_key "$WORK_VM" "${VM_SSH_KEY}.pub"
fi
tart_wait_for_ssh "$WORK_VM" "$VM_SSH_KEY"

# ── Run remaining stages ────────────────────────────────────────────────
CURRENT="$START_FROM"
while true; do
  NEXT=$(stage_above "$CURRENT")
  [[ "$NEXT" == "done" ]] && break
  if ! stage_in_scope "$NEXT"; then
    echo "==> Reached target stage; stopping orchestration after stage $CURRENT." >&2
    break
  fi
  case "$NEXT" in
  toolchain)
    bash "$SCRIPT_DIR/stage1-toolchain.sh" "$WORK_VM" "$IP"
    tart_stop_vm "$WORK_VM"
    tart_vm_exists "$SNAP1" && tart delete "$SNAP1"
    tart clone "$WORK_VM" "$SNAP1"
    echo ">>> Snapshotted toolchain layer as $SNAP1" >&2
    tart_run_vm_bg "$WORK_VM" "$PID_FILE"
    IP=$(tart_wait_for_ip "$WORK_VM")
    tart_wait_for_ssh "$WORK_VM" "$VM_SSH_KEY"
    ;;
  project)
    bash "$SCRIPT_DIR/stage2-project.sh" "$WORK_VM" "$IP"
    tart_stop_vm "$WORK_VM"
    tart_vm_exists "$SNAP2" && tart delete "$SNAP2"
    tart clone "$WORK_VM" "$SNAP2"
    echo ">>> Snapshotted project layer as $SNAP2" >&2
    tart_run_vm_bg "$WORK_VM" "$PID_FILE"
    IP=$(tart_wait_for_ip "$WORK_VM")
    tart_wait_for_ssh "$WORK_VM" "$VM_SSH_KEY"
    ;;
  starting-point)
    bash "$SCRIPT_DIR/stage3-starting-point.sh" "$WORK_VM" "$IP" "$DIRTY_MODE"
    tart_stop_vm "$WORK_VM"
    tart_vm_exists "$SNAP3" && tart delete "$SNAP3"
    tart clone "$WORK_VM" "$SNAP3"
    echo ">>> Snapshotted starting-point layer as $SNAP3" >&2
    tart_run_vm_bg "$WORK_VM" "$PID_FILE"
    IP=$(tart_wait_for_ip "$WORK_VM")
    tart_wait_for_ssh "$WORK_VM" "$VM_SSH_KEY"
    ;;
  esac
  CURRENT="$NEXT"
done

cat <<DONE >&2

------------------------------------------------------------------------------
   VM '$WORK_VM' is ready at IP $IP

   SSH in:
     ssh -i ~/.ssh/ah-test-vm admin@$IP

   Run the workspace tests:
     ssh -i ~/.ssh/ah-test-vm admin@$IP \\
       'cd ~/agent-harbor && source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \\
        STUBS=\$(nix build --no-link --print-out-paths nixpkgs#macfuse-stubs) && \\
        nix develop --command bash -c "export PKG_CONFIG_PATH_FOR_TARGET=\\\$STUBS/lib/pkgconfig:\\\$PKG_CONFIG_PATH_FOR_TARGET; AH_TEST_RESOURCE_GUARD=1 cargo nextest run --workspace"'

   Snapshots created:
     $SNAP1 (toolchain)
     $SNAP2 (project)
     $SNAP3 (starting-point)
------------------------------------------------------------------------------
DONE
echo "$IP"
