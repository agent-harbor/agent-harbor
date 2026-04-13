#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

wsbench_need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "missing dependency: $1" >&2
    exit 1
  fi
}

wsbench_resolve_binary() {
  local repo_root="$1"
  local name="$2"
  local debug_path="$repo_root/target/debug/$name"
  local release_path="$repo_root/target/release/$name"

  if [ -x "$debug_path" ]; then
    printf '%s\n' "$debug_path"
    return 0
  fi

  if [ -x "$release_path" ]; then
    printf '%s\n' "$release_path"
    return 0
  fi

  echo "required binary not found: $name" >&2
  echo "looked for:" >&2
  echo "  $debug_path" >&2
  echo "  $release_path" >&2
  return 1
}

wsbench_maybe_resolve_binary() {
  local repo_root="$1"
  local name="$2"

  if wsbench_resolve_binary "$repo_root" "$name" 2>/dev/null; then
    return 0
  fi

  return 1
}

wsbench_require_positive_int() {
  local name="$1"
  local value="$2"

  if ! [[ "$value" =~ ^[1-9][0-9]*$ ]]; then
    echo "$name must be a positive integer, got: $value" >&2
    exit 1
  fi
}

wsbench_require_flag_01() {
  local name="$1"
  local value="$2"

  if ! [[ "$value" =~ ^[01]$ ]]; then
    echo "$name must be 0 or 1, got: $value" >&2
    exit 1
  fi
}

wsbench_require_fraction() {
  local name="$1"
  local value="$2"

  if ! [[ "$value" =~ ^([0-9]+([.][0-9]+)?|[.][0-9]+)$ ]]; then
    echo "$name must be numeric in [0,1], got: $value" >&2
    exit 1
  fi

  if ! python3 - "$value" <<'PY'; then
import sys
v = float(sys.argv[1])
sys.exit(0 if 0.0 <= v <= 1.0 else 1)
PY
    echo "$name must be within [0,1], got: $value" >&2
    exit 1
  fi
}

wsbench_prepare_agentfs_env() {
  local repo_root="$1"
  local out_root="$2"
  local hostfs_root_default="$out_root/agentfs-hostfs"
  local mount_point_default="$out_root/agentfs-mount"

  export WSBENCH_AGENTFS_HOSTFS_ROOT="${WSBENCH_AGENTFS_HOSTFS_ROOT:-$hostfs_root_default}"
  export WSBENCH_AGENTFS_MOUNT_POINT="${WSBENCH_AGENTFS_MOUNT_POINT:-$mount_point_default}"
  export WSBENCH_KEEP_AGENTFS_MOUNT="${WSBENCH_KEEP_AGENTFS_MOUNT:-0}"
  export WSBENCH_REPO_ROOT="$repo_root"
  export WSBENCH_INTERNAL_OUT_ROOT="$out_root"

  wsbench_require_flag_01 WSBENCH_KEEP_AGENTFS_MOUNT "$WSBENCH_KEEP_AGENTFS_MOUNT"

  export WSBENCH_RUNNER="${WSBENCH_RUNNER:-$(wsbench_resolve_binary "$repo_root" workspace_bench)}"
  export WSBENCH_DAEMONCTL="${WSBENCH_DAEMONCTL:-$(wsbench_resolve_binary "$repo_root" ah-fs-snapshots-daemonctl)}"
  if [ -z "${WSBENCH_CONTROL_CLI:-}" ]; then
    if WSBENCH_CONTROL_CLI_BIN="$(wsbench_maybe_resolve_binary "$repo_root" agentfs-control-cli)"; then
      export WSBENCH_CONTROL_CLI="$WSBENCH_CONTROL_CLI_BIN"
    else
      export WSBENCH_CONTROL_CLI=""
    fi
  fi
}

wsbench_control_cli() {
  if [ -n "${WSBENCH_CONTROL_CLI:-}" ] && [ -x "$WSBENCH_CONTROL_CLI" ]; then
    "$WSBENCH_CONTROL_CLI" "$@"
    return 0
  fi

  (
    cd "$WSBENCH_REPO_ROOT"
    CARGO_TARGET_DIR="${WSBENCH_CONTROL_CLI_TARGET_DIR:-$WSBENCH_INTERNAL_OUT_ROOT/control-cli-target}" \
      cargo run -q -p agentfs-control-cli -- "$@"
  )
}

wsbench_prepare_agentfs_mount() {
  local repo_root="$1"

  export AH_ENABLE_AGENTFS_PROVIDER=1
  export AGENTFS_FUSE_HOSTFS_ROOT="$WSBENCH_AGENTFS_HOSTFS_ROOT"
  export AGENTFS_FUSE_MOUNT_POINT="$WSBENCH_AGENTFS_MOUNT_POINT"

  mkdir -p "$WSBENCH_AGENTFS_HOSTFS_ROOT" "$WSBENCH_AGENTFS_MOUNT_POINT"

  local socket_path
  socket_path="${AH_FS_SNAPSHOTS_DAEMON_SOCKET:-$("$WSBENCH_DAEMONCTL" print-socket-path)}"

  if ! "$WSBENCH_DAEMONCTL" --socket-path "$socket_path" ping >/dev/null 2>&1; then
    cat >&2 <<EOF
AH snapshots daemon is not reachable at:
  $socket_path

Start it with:
  AGENTFS_FUSE_AUTOMOUNT=0 scripts/start-ah-fs-snapshots-daemon.sh --debug --no-build --skip-mount
EOF
    exit 1
  fi

  export AH_FS_SNAPSHOTS_DAEMON_SOCKET="$socket_path"

  local status_json
  local state
  status_json="$("$WSBENCH_DAEMONCTL" --socket-path "$socket_path" fuse status --json --allow-not-ready)"
  state="$(printf '%s' "$status_json" | jq -r '.state // "unknown"')"
  if [ "$state" = "running" ]; then
    echo "Unmounting existing AgentFS FUSE mount before benchmark reconfiguration" >&2
    "$WSBENCH_DAEMONCTL" --socket-path "$socket_path" fuse unmount >/dev/null 2>&1 || true
  fi

  echo "Mounting AgentFS FUSE with HostFS backstore" >&2
  "$WSBENCH_DAEMONCTL" --socket-path "$socket_path" fuse mount \
    --mount-point "$WSBENCH_AGENTFS_MOUNT_POINT" \
    --uid "$(id -u)" \
    --gid "$(id -g)" \
    --backstore hostfs \
    --hostfs-root "$WSBENCH_AGENTFS_HOSTFS_ROOT"

  local control_path="$WSBENCH_AGENTFS_MOUNT_POINT/.agentfs/control"
  local deadline=$((SECONDS + 15))
  while [ $SECONDS -lt $deadline ]; do
    if [ -f "$control_path" ]; then
      return 0
    fi
    sleep 0.1
  done

  echo "AgentFS mount did not become ready: missing $control_path" >&2
  exit 1
}

wsbench_cleanup_agentfs_mount() {
  if [ "${WSBENCH_KEEP_AGENTFS_MOUNT:-0}" = "1" ]; then
    return 0
  fi

  if [ -n "${AH_FS_SNAPSHOTS_DAEMON_SOCKET:-}" ] && [ -x "${WSBENCH_DAEMONCTL:-}" ]; then
    "$WSBENCH_DAEMONCTL" --socket-path "$AH_FS_SNAPSHOTS_DAEMON_SOCKET" fuse unmount >/dev/null 2>&1 || true
  fi
}

wsbench_create_base_clone() {
  local repo_root="$1"
  local commit="$2"
  local clone_dir="$3"

  if [ -e "$clone_dir" ]; then
    echo "Refusing to overwrite existing base repo: $clone_dir" >&2
    exit 1
  fi

  echo "Creating normal git clone for benchmark base: $clone_dir" >&2
  git -C "$repo_root" clone --shared "$repo_root" "$clone_dir" >/dev/null
  git -C "$clone_dir" checkout --detach "$commit" >/dev/null

  local got_head
  got_head="$(git -C "$clone_dir" rev-parse HEAD)"
  if [ "$got_head" != "$commit" ]; then
    echo "base clone HEAD mismatch: got=$got_head expected=$commit" >&2
    exit 1
  fi
}

wsbench_parse_control_id() {
  local key="$1"
  local output="$2"

  printf '%s\n' "$output" | sed -n "s/.*${key}=\\([^[:space:]]*\\).*/\\1/p" | head -1
}

wsbench_seed_agentfs_repo_from_clone() {
  local clone_dir="$1"
  local repo_name="$2"
  local seed_label="$3"

  local snapshot_output
  local snapshot_id
  local branch_output
  local branch_id
  local repo_path

  snapshot_output="$(wsbench_control_cli --mount "$WSBENCH_AGENTFS_MOUNT_POINT" snapshot-create --name "$seed_label")"
  snapshot_id="$(wsbench_parse_control_id SNAPSHOT_ID "$snapshot_output")"
  if [ -z "$snapshot_id" ]; then
    echo "failed to parse snapshot id from: $snapshot_output" >&2
    exit 1
  fi

  branch_output="$(wsbench_control_cli --mount "$WSBENCH_AGENTFS_MOUNT_POINT" branch-create --snapshot "$snapshot_id" --name "$seed_label")"
  branch_id="$(wsbench_parse_control_id BRANCH_ID "$branch_output")"
  if [ -z "$branch_id" ]; then
    echo "failed to parse branch id from: $branch_output" >&2
    exit 1
  fi

  repo_path="$WSBENCH_AGENTFS_MOUNT_POINT/branches/$branch_id/$repo_name"
  mkdir -p "$repo_path"

  echo "Copying primed repo into AgentFS seed branch: $repo_path" >&2
  cp -a "$clone_dir/." "$repo_path/"
  sync

  local got_head
  got_head="$(git -C "$repo_path" rev-parse HEAD)"
  local expected_head
  expected_head="$(git -C "$clone_dir" rev-parse HEAD)"
  if [ "$got_head" != "$expected_head" ]; then
    echo "copied AgentFS repo HEAD mismatch: got=$got_head expected=$expected_head" >&2
    exit 1
  fi

  printf '%s\n' "$repo_path"
}
