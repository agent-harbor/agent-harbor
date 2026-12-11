#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Start the AgentHarborFS snapshots daemon. Requires sudo for the daemon process and mount.
#
# Usage:
#   ./scripts/start-ah-fs-snapshots-daemon.sh [OPTIONS]
#
# Options:
#   --debug       Build and use debug binaries (default: release)
#   --no-build    Skip the build step (use existing binaries)
#   --skip-mount  Start the daemon but skip auto-mounting

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

OS_NAME="$(uname -s)"

# ── Identity normalization ───────────────────────────────────────────────────
# This script is designed to be invoked as the *user* — it escalates only
# the daemon launch and a few specific operations via internal `sudo` calls.
# When the entire script is itself invoked via `sudo` (e.g. by an automation
# wrapper that has a NOPASSWD drop-in), `id -u` returns 0 and
# `XDG_RUNTIME_DIR` is scrubbed, which would push the daemon's runtime
# files under `/run/user/0/` instead of the original user's `/run/user/$UID/`.
# That breaks any client (daemonctl, the bench, etc.) that resolves the
# socket path from the user's identity.  Honor `SUDO_UID`/`SUDO_USER` to
# restore the original user's view; internal `sudo` calls then become
# no-ops since we're already root.
if [ "$(id -u)" = "0" ] && [ -n "${SUDO_UID:-}" ]; then
  REAL_UID="$SUDO_UID"
  REAL_GID="${SUDO_GID:-$SUDO_UID}"
  REAL_USER="${SUDO_USER:-root}"
  : "${XDG_RUNTIME_DIR:=/run/user/$SUDO_UID}"
  export XDG_RUNTIME_DIR
  # `$HOME` was set by sudo to root's home; restore it from getent so
  # the Darwin runtime-base computation and any user-relative paths
  # continue to point at the original user's directories.
  if real_home="$(getent passwd "$SUDO_UID" 2>/dev/null | cut -d: -f6)" &&
    [ -n "$real_home" ]; then
    export HOME="$real_home"
  fi
else
  REAL_UID="$(id -u)"
  REAL_GID="$(id -g)"
  REAL_USER="$(id -un)"
fi

# ── Parse flags ──────────────────────────────────────────────────────────────
BUILD_MODE="release"
DO_BUILD=1
DO_MOUNT=1

for arg in "$@"; do
  case "$arg" in
  --debug) BUILD_MODE="debug" ;;
  --no-build) DO_BUILD=0 ;;
  --skip-mount) DO_MOUNT=0 ;;
  *)
    echo "Unknown option: $arg"
    echo "Usage: $0 [--debug] [--no-build] [--skip-mount]"
    exit 1
    ;;
  esac
done

# ── Runtime directories ─────────────────────────────────────────────────────
if [ "$OS_NAME" = "Darwin" ]; then
  RUNTIME_BASE="${XDG_RUNTIME_DIR:-$HOME/Library/Caches/agent-harbor/run}"
else
  RUNTIME_BASE="${XDG_RUNTIME_DIR:-/run/user/$REAL_UID}"
fi

is_mount_point_mounted() {
  local mount_point="$1"
  grep -Fq " $mount_point " /proc/self/mountinfo 2>/dev/null
}

prepare_mount_point_for_mount() {
  local mount_point="$1"

  if is_mount_point_mounted "$mount_point"; then
    echo "Detected existing mount at $mount_point; attempting to unmount stale mount..."
    sudo fusermount -u "$mount_point" >/dev/null 2>&1 || sudo umount "$mount_point" >/dev/null 2>&1 || true
  fi

  if is_mount_point_mounted "$mount_point"; then
    echo "Mount point $mount_point is already mounted and could not be unmounted"
    return 1
  fi

  if [ -d "$mount_point" ] && find "$mount_point" -mindepth 1 -maxdepth 1 -print -quit | grep -q .; then
    local backup="${mount_point}.stale.$(date +%Y%m%d-%H%M%S)"
    echo "Mount point $mount_point is non-empty; moving existing contents to $backup"
    mkdir -p "$backup"
    while IFS= read -r -d '' entry; do
      if ! mv "$entry" "$backup/" 2>/dev/null; then
        sudo mv "$entry" "$backup/"
      fi
    done < <(find "$mount_point" -mindepth 1 -maxdepth 1 -print0)
  fi

  return 0
}

# ── Paths ────────────────────────────────────────────────────────────────────
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
# Cargo build output root. The devshell relocates this out of the worktree via
# CARGO_TARGET_DIR; fall back to the in-tree $REPO_ROOT/target when unset.
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Prefer NixOS's setuid sudo wrapper over the plain store copy.
source "$SCRIPT_DIR/lib/suid-wrappers-path.sh"
# Record the launched daemon's PID so the stop scripts signal only it.
source "$SCRIPT_DIR/lib/recorded-daemon-process.sh"

# ── FUSE availability detection ──────────────────────────────────────────────
# macOS mounts the AgentHarborFS dev filesystem via *interpose* (a userspace dylib
# shim driven by agentharborfs-daemon), NOT via macFUSE — so the daemon and its
# auto-mount work fine without a loaded macFUSE kernel/system extension. The
# only piece that needs macFUSE is the optional `agentharborfs-fuse-host` build (it
# links against fuse.pc), which is used exclusively by the *Linux* FUSE mount
# path. We therefore source the detector to learn FUSE availability and skip
# only that build below (see the build block), instead of skipping the whole
# daemon start on macOS. `--skip-mount` still starts the daemon with no mount.
source "$SCRIPT_DIR/lib/detect-fuse.sh"

# Source test filesystem config for dataset restriction flags.
# This provides ZFS_POOL, CACHE_DIR, etc. used to restrict the daemon
# to only operate on test datasets (preventing accidental host snapshots).
source "$SCRIPT_DIR/test-filesystems-config.sh"

# Ensure btrfs qgroups are enabled on the test mount so the bench's
# per-snapshot byte counter (Milestone 4, commit b2ac6fab2) returns
# real numbers instead of None. Idempotent — re-enabling on an
# already-enabled fs is a no-op + warning that we swallow. Runs
# under sudo because this script has passwordless sudo via the
# agent-iteration drop-in; we never have a separate sudoers entry
# for `btrfs quota`. Skipped silently when the test mount or btrfs
# binary aren't present (host without btrfs / pre-bootstrap state).
if [ -d "$CACHE_DIR/btrfs_mount/test_subvol" ] && command -v btrfs >/dev/null 2>&1; then
  sudo btrfs quota enable "$CACHE_DIR/btrfs_mount" 2>/dev/null || true
  # `rescan -w` blocks until counts catch up with existing content;
  # without it, fresh qgroups report 0 until the next snapshot.
  sudo btrfs quota rescan -w "$CACHE_DIR/btrfs_mount" 2>/dev/null || true
fi

# Restore terminal settings in case a previous daemon corrupted them.
stty sane 2>/dev/null || true

DAEMON_BIN="$TARGET_ROOT/$BUILD_MODE/ah-fs-snapshots-daemon"
CLI_BIN="$TARGET_ROOT/$BUILD_MODE/ah-fs-snapshots-daemonctl"
HOST_BIN="${AGENTHARBORFS_FUSE_HOST_BIN:-$TARGET_ROOT/$BUILD_MODE/agentharborfs-fuse-host}"
INTERPOSE_DAEMON_BIN="${AGENTHARBORFS_INTERPOSE_DAEMON_BIN:-$TARGET_ROOT/$BUILD_MODE/agentharborfs-daemon}"
# The daemon's default interpose runtime directory. Empty unless the caller
# names one: the daemon then defaults to `<per-user root>/interpose`, the only
# place it serves (a directory outside the per-user root is refused).
RUNTIME_INTERPOSE_DIR="${AGENTHARBORFS_INTERPOSE_RUNTIME_DIR:-}"

NEED_SUDO=1
if [ "$OS_NAME" = "Darwin" ] && [ "$DO_MOUNT" = "0" ]; then
  NEED_SUDO=0
fi

# ── Sudo ─────────────────────────────────────────────────────────────────────
if [ "$NEED_SUDO" = "1" ] && ! sudo -n true >/dev/null 2>&1; then
  echo "sudo authentication required to start the AgentHarborFS snapshots daemon..."
  if ! sudo -v; then
    echo "sudo auth failed; cannot start daemon"
    exit 1
  fi
fi

# ── Reclaim root-owned target artefacts ─────────────────────────────────────
# Previous runs of this script (before the "build as $SUDO_USER" fix) may have
# left target/ artefacts owned by root, which would block the user-side cargo
# build below.  Idempotently restore ownership when running as root via sudo.
if [ "$(id -u)" = "0" ] && [ -n "${SUDO_USER:-}" ]; then
  TARGET_DIR="$TARGET_ROOT/$BUILD_MODE"
  if [ -d "$TARGET_DIR" ] && find "$TARGET_DIR" -user 0 -print -quit 2>/dev/null | grep -q .; then
    echo "Reclaiming root-owned artefacts under $TARGET_DIR for $SUDO_USER ..."
    chown -R --from=0 "$SUDO_USER:$SUDO_GID" "$TARGET_DIR" 2>/dev/null || true
  fi
fi

# ── Build ────────────────────────────────────────────────────────────────────
if [ "$DO_BUILD" = "1" ]; then
  CARGO_FLAGS=()
  [ "$BUILD_MODE" = "release" ] && CARGO_FLAGS+=(--release)

  echo "Building daemon binaries ($BUILD_MODE)..."
  # When invoked via sudo (e.g. NOPASSWD dev workflow), `id -u`==0.  Running
  # `cargo build` as root would write target/ artefacts root-owned, breaking
  # subsequent user-side rebuilds (and `cargo` itself if its rust-toolchain
  # resolves a per-user toolchain).  Drop back to the original user for
  # the build step so artefacts stay owned by the invoking developer.
  CARGO_PREFIX=()
  if [ "$(id -u)" = "0" ] && [ -n "${SUDO_USER:-}" ]; then
    CARGO_PREFIX=(sudo -u "$SUDO_USER" -H -E)
  fi
  "${CARGO_PREFIX[@]}" cargo build "${CARGO_FLAGS[@]}" --package ah-fs-snapshots-daemon --bins
  "${CARGO_PREFIX[@]}" cargo build "${CARGO_FLAGS[@]}" --package agentharborfs-daemon
  # The FUSE host links against macFUSE (fuse.pc) and is only used by the Linux
  # FUSE mount path; macOS mounts via interpose (agentharborfs-daemon, built above),
  # which needs no macFUSE. Skip it on macOS when macFUSE is unavailable so the
  # daemon still builds and starts (and auto-mounts via interpose). Linux is
  # unchanged.
  if [ "$DO_MOUNT" = "1" ]; then
    if [ "$OS_NAME" = "Darwin" ] && [ -n "${AH_TEST_FUSE_UNAVAILABLE:-}" ]; then
      echo "Skipping agentharborfs-fuse-host build: ${AH_TEST_FUSE_UNAVAILABLE}"
      echo "(macOS mounts via interpose; the FUSE host is not required.)"
    else
      "${CARGO_PREFIX[@]}" cargo build "${CARGO_FLAGS[@]}" --package agentharborfs-fuse-host --features fuse
    fi
  fi
fi

if [ ! -x "$DAEMON_BIN" ]; then
  echo "ERROR: Daemon binary not found at $DAEMON_BIN"
  echo "Run without --no-build, or build manually first."
  exit 1
fi

# ── Worktree-isolated paths (computed BEFORE sudo) ───────────────────────────
# Worktree isolation: compute the socket path BEFORE running sudo.
# The daemon runs as root and can't detect the git worktree properly,
# so we use daemonctl (running as the user) to compute the correct path.
#
# IMPORTANT: We deliberately ignore AH_FS_SNAPSHOTS_DAEMON_SOCKET here because
# that env var may point to the system-wide (systemd socket-activated) daemon.
# These dev scripts must only target the worktree-specific dev daemon.
SOCKET_PATH="$(env -u AH_FS_SNAPSHOTS_DAEMON_SOCKET "$CLI_BIN" print-socket-path)"

if [ -n "${AGENTHARBORFS_FUSE_RUNTIME_DIR:-}" ]; then
  FUSE_RUNTIME_DIR="$AGENTHARBORFS_FUSE_RUNTIME_DIR"
else
  FUSE_RUNTIME_DIR="$("$CLI_BIN" print-fuse-runtime-dir)"
fi

if [ -n "${AH_FS_SNAPSHOTS_LOG_DIR:-}" ]; then
  LOG_DIR="$AH_FS_SNAPSHOTS_LOG_DIR"
else
  LOG_DIR="$("$CLI_BIN" print-log-dir)"
fi

mkdir -p "$LOG_DIR"

# Clear previous daemon/interpose logs (they may be root-owned).
echo "Clearing previous AgentHarborFS daemon logs in $LOG_DIR ..."
if [ "$NEED_SUDO" = "1" ]; then
  sudo rm -f "$LOG_DIR"/*.log 2>/dev/null || true
  sudo rm -f "$FUSE_RUNTIME_DIR/agentharborfs-fuse-host.log" 2>/dev/null || true
else
  rm -f "$LOG_DIR"/*.log 2>/dev/null || true
  rm -f "$FUSE_RUNTIME_DIR/agentharborfs-fuse-host.log" 2>/dev/null || true
fi

# Ensure socket directory exists and is private
SOCKET_DIR="$(dirname "$SOCKET_PATH")"
mkdir -p "$SOCKET_DIR"
chmod 700 "$SOCKET_DIR" || true

# Ensure FUSE runtime directory exists
mkdir -p "$FUSE_RUNTIME_DIR"

# ── Pre-flight checks ────────────────────────────────────────────────────────
if "$CLI_BIN" --socket-path "$SOCKET_PATH" ping 2>/dev/null; then
  echo "AH filesystem snapshots daemon is already running (socket: $SOCKET_PATH)"
  exit 1
fi

# The launched daemon's PID and start time. The stop scripts signal only the
# process recorded here, and only while it is still that process; they never
# look the daemon up by name or command line (see
# scripts/lib/recorded-daemon-process.sh). The record sits next to the socket,
# in this worktree's own runtime directory. It must not be `$SOCKET_PATH.pid`:
# that is the daemon's own PID sidecar (socket_path.with_extension("pid") in
# crates/ah-fs-snapshots-daemon/src/main.rs), which the daemon overwrites with
# a bare PID at startup and deletes on exit.
DAEMON_RECORD="$SOCKET_PATH.launched"
# Written by the launched process itself (`echo $$` before it execs the
# daemon) when it is started through `sudo -b`, which does not report the PID.
LAUNCH_PID_FILE="$SOCKET_PATH.launch-pid"

# A daemon this script launched earlier that no longer answers its socket
# (wedged, or still starting) would be orphaned by a second launch: the new
# record replaces its record, and nothing could stop it any more.
if PREVIOUS="$(ahfsd_live_record "$DAEMON_RECORD")" && [ -n "$PREVIOUS" ]; then
  echo "A previously launched daemon is still running but not answering on $SOCKET_PATH:"
  echo "  PID ${PREVIOUS%% *} (started ${PREVIOUS#* })"
  echo "Stop it first with: just stop-ah-fs-snapshots-daemon"
  exit 1
fi
ahfsd_remove_file "$DAEMON_RECORD"
ahfsd_remove_file "$LAUNCH_PID_FILE"

# Clean up stale socket if it exists
if [ -e "$SOCKET_PATH" ]; then
  echo "Warning: found stale socket, removing..."
  if [ "$NEED_SUDO" = "1" ]; then
    sudo rm -f "$SOCKET_PATH"
  else
    rm -f "$SOCKET_PATH"
  fi
fi

# ── Start daemon ─────────────────────────────────────────────────────────────
if [ "$NEED_SUDO" = "1" ]; then
  echo "Launching AH filesystem snapshots daemon ($BUILD_MODE) with sudo..."
else
  echo "Launching AH filesystem snapshots daemon ($BUILD_MODE) without sudo (--skip-mount on macOS)..."
fi
echo "Socket: $SOCKET_PATH"
echo "FUSE runtime: $FUSE_RUNTIME_DIR"
echo "Log dir: $LOG_DIR"
echo "Stop it with: just stop-ah-fs-snapshots-daemon"

# On NixOS, the fusermount3 binary in /nix/store lacks the suid bit required for
# non-root users to mount FUSE filesystems. The suid wrapper lives at
# /run/wrappers/bin/fusermount3. Prepend it to PATH so that the fuser crate's
# detect_fusermount_bin() finds the suid wrapper first.
DAEMON_PATH="/run/wrappers/bin:$PATH"

# Determine allowed ZFS dataset(s) based on native vs file-backed mode.
ALLOWED_ZFS_ARGS=()
if [ -n "${AH_ZFS_NATIVE_PARENT:-}" ]; then
  ALLOWED_ZFS_ARGS+=(--allowed-zfs-dataset "$AH_ZFS_NATIVE_PARENT/$ZFS_POOL/test_dataset")
fi
ALLOWED_ZFS_ARGS+=(--allowed-zfs-dataset "$ZFS_POOL/test_dataset")

# Launch the daemon inside a system-level transient systemd service so it:
#   1. Lives in system.slice, NOT user@1000.service.  Otherwise, when the
#      kernel OOM-killer takes out `systemd --user` (observed during
#      self-hosting `just test-rust` runs with rust-lld + rust-analyzer
#      thrashing memory), systemd[1] cascade-kills every process in the
#      user cgroup — including the daemon and the FUSE host.
#   2. Has OOMScoreAdjust=-1000 (immune from kernel oom-killer choosing it)
#      and LimitNOFILE=524288 (the default 1024 soft cap is exhausted by
#      a single git clone of agent-harbor through the HostFs backstore).
#
# Service (not scope) form: systemd-run returns immediately for services,
# so no `sudo -b` is needed.  If a previous launch left the transient unit
# in a failed/inactive state, reset+stop it so the new invocation can
# claim the same unit name.
# Unique unit name per launch so we don't collide with a stuck previous
# transient unit whose cgroup still has unreaped zombie FUSE-host children
# (those keep systemd's deactivating state until init reaps them, and any
# new ExecStart on the same unit name gets caught by the pending stop job's
# eventual SIGKILL).  Stop script reads the chosen name from $SOCKET_PATH.unit.
UNIT_TAG="$(date +%s)-$$"
UNIT_NAME="ah-fs-snapshots-daemon-$REAL_UID-$UNIT_TAG.service"
UNIT_TRACK_FILE="$SOCKET_PATH.unit"

if command -v systemd-run >/dev/null 2>&1; then
  # Best-effort cleanup of the legacy fixed-name unit, in case an older
  # script version left it around.  Not required for correctness.
  sudo systemctl reset-failed "ah-fs-snapshots-daemon-$REAL_UID.service" 2>/dev/null || true
  sudo systemctl stop --no-block "ah-fs-snapshots-daemon-$REAL_UID.service" 2>/dev/null || true
  sudo systemd-run \
    --system \
    --slice=system.slice \
    --unit="$UNIT_NAME" \
    --collect \
    --property=OOMScoreAdjust=-1000 \
    --property=LimitNOFILE=524288 \
    --property=TasksMax=infinity \
    --setenv=PATH="$DAEMON_PATH" \
    --setenv=RUST_LOG="${AH_DAEMON_RUST_LOG:-info}" \
    --setenv=AGENTHARBORFS_FUSE_HOST_BIN="$HOST_BIN" \
    --setenv=AGENTHARBORFS_INTERPOSE_DAEMON_BIN="$INTERPOSE_DAEMON_BIN" \
    --setenv=AGENTHARBORFS_INTERPOSE_RUNTIME_DIR="$RUNTIME_INTERPOSE_DIR" \
    --setenv=AGENTHARBORFS_FUSE_RUNTIME_DIR="$FUSE_RUNTIME_DIR" \
    --setenv=AH_DEV_MODE="${AH_DEV_MODE:-}" \
    --setenv=AGENTHARBORFS_HOSTFS_HANDLE_CACHE="${AGENTHARBORFS_HOSTFS_HANDLE_CACHE:-}" \
    --setenv=AGENTHARBORFS_FUSE_PASSTHROUGH="${AGENTHARBORFS_FUSE_PASSTHROUGH:-}" \
    --setenv=AGENTHARBORFS_FUSE_PROFILE_OPS_FILE="${AGENTHARBORFS_FUSE_PROFILE_OPS_FILE:-}" \
    --setenv=XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$REAL_UID}" \
    "$DAEMON_BIN" --socket-path "$SOCKET_PATH" --log-level "${AH_DAEMON_LOG_LEVEL:-info}" --log-dir "$LOG_DIR" \
    "${ALLOWED_ZFS_ARGS[@]}" \
    --allowed-btrfs-path "$CACHE_DIR/btrfs_mount"
  # Record which unit name was used so the stop script can target it.
  printf '%s\n' "$UNIT_NAME" | sudo tee "$UNIT_TRACK_FILE" >/dev/null
  # The unit's main process is the daemon. `systemctl show` needs no
  # privileges; MainPID stays 0 until systemd has forked it.
  LAUNCHED_PID=""
  for _ in {1..50}; do
    LAUNCHED_PID="$(systemctl show -p MainPID --value "$UNIT_NAME" 2>/dev/null || true)"
    case "$LAUNCHED_PID" in
    '' | 0 | *[!0-9]*) LAUNCHED_PID="" ;;
    *) break ;;
    esac
    sleep 0.1
  done
else
  # Fallback for systems without systemd-run.
  if [ "$OS_NAME" = "Darwin" ]; then
    # macOS does not provide prlimit/choom or systemd; launch the daemon directly.
    if [ "$NEED_SUDO" = "1" ]; then
      # `sudo -b` does not report the PID of what it started. The launched
      # shell writes its own PID, then execs the daemon (through `env`, which
      # execs too), so the PID it wrote is the daemon's.
      # shellcheck disable=SC2016 # $$ and $@ are expanded by the inner shell.
      sudo -b \
        /bin/sh -c 'echo "$$" >"$0"; exec "$@"' "$LAUNCH_PID_FILE" \
        env \
        PATH="$DAEMON_PATH" \
        RUST_LOG="${AH_DAEMON_RUST_LOG:-info}" \
        AGENTHARBORFS_FUSE_HOST_BIN="$HOST_BIN" \
        AGENTHARBORFS_INTERPOSE_DAEMON_BIN="$INTERPOSE_DAEMON_BIN" \
        AGENTHARBORFS_INTERPOSE_RUNTIME_DIR="$RUNTIME_INTERPOSE_DIR" \
        AGENTHARBORFS_FUSE_RUNTIME_DIR="$FUSE_RUNTIME_DIR" \
        AGENTHARBORFS_FUSE_PROFILE_OPS_FILE="${AGENTHARBORFS_FUSE_PROFILE_OPS_FILE:-}" \
        "$DAEMON_BIN" --socket-path "$SOCKET_PATH" --log-level "${AH_DAEMON_LOG_LEVEL:-info}" --log-dir "$LOG_DIR" \
        "${ALLOWED_ZFS_ARGS[@]}" \
        --allowed-btrfs-path "$CACHE_DIR/btrfs_mount" \
        >/dev/null 2>&1
    else
      env \
        PATH="$DAEMON_PATH" \
        RUST_LOG="${AH_DAEMON_RUST_LOG:-info}" \
        AGENTHARBORFS_FUSE_HOST_BIN="$HOST_BIN" \
        AGENTHARBORFS_INTERPOSE_DAEMON_BIN="$INTERPOSE_DAEMON_BIN" \
        AGENTHARBORFS_INTERPOSE_RUNTIME_DIR="$RUNTIME_INTERPOSE_DIR" \
        AGENTHARBORFS_FUSE_RUNTIME_DIR="$FUSE_RUNTIME_DIR" \
        AGENTHARBORFS_FUSE_PROFILE_OPS_FILE="${AGENTHARBORFS_FUSE_PROFILE_OPS_FILE:-}" \
        "$DAEMON_BIN" --socket-path "$SOCKET_PATH" --log-level "${AH_DAEMON_LOG_LEVEL:-info}" --log-dir "$LOG_DIR" \
        "${ALLOWED_ZFS_ARGS[@]}" \
        --allowed-btrfs-path "$CACHE_DIR/btrfs_mount" \
        >/dev/null 2>&1 &
      # `env` execs the daemon, so the job's PID is the daemon's.
      LAUNCHED_PID="$!"
    fi
  else
    # Linux: apply prlimit + choom when available, then run detached under sudo.
    # As on macOS, the launched shell writes its PID and execs the chain;
    # prlimit and choom exec the daemon, so that PID is the daemon's.
    # shellcheck disable=SC2016 # $$ and $@ are expanded by the inner shell.
    sudo -b \
      PATH="$DAEMON_PATH" \
      RUST_LOG="${AH_DAEMON_RUST_LOG:-info}" \
      AGENTHARBORFS_FUSE_HOST_BIN="$HOST_BIN" \
      AGENTHARBORFS_INTERPOSE_DAEMON_BIN="$INTERPOSE_DAEMON_BIN" \
      AGENTHARBORFS_INTERPOSE_RUNTIME_DIR="$RUNTIME_INTERPOSE_DIR" \
      AGENTHARBORFS_FUSE_RUNTIME_DIR="$FUSE_RUNTIME_DIR" \
      AGENTHARBORFS_FUSE_PROFILE_OPS_FILE="${AGENTHARBORFS_FUSE_PROFILE_OPS_FILE:-}" \
      /bin/sh -c 'echo "$$" >"$0"; exec "$@"' "$LAUNCH_PID_FILE" \
      prlimit --nofile=131072:524288 --as=unlimited \
      choom -n -1000 -- \
      "$DAEMON_BIN" --socket-path "$SOCKET_PATH" --log-level "${AH_DAEMON_LOG_LEVEL:-info}" --log-dir "$LOG_DIR" \
      "${ALLOWED_ZFS_ARGS[@]}" \
      --allowed-btrfs-path "$CACHE_DIR/btrfs_mount" \
      >/dev/null 2>&1
  fi
fi

# Record the daemon's PID before waiting for it, so that a daemon which never
# becomes ready can still be stopped.
if [ -z "${LAUNCHED_PID:-}" ]; then
  for _ in {1..50}; do
    LAUNCHED_PID="$(ahfsd_read_file "$LAUNCH_PID_FILE" | head -1)"
    case "$LAUNCHED_PID" in
    '' | *[!0-9]*) LAUNCHED_PID="" ;;
    *) break ;;
    esac
    sleep 0.1
  done
  ahfsd_remove_file "$LAUNCH_PID_FILE"
fi
if [ -n "${LAUNCHED_PID:-}" ] && ahfsd_record_pid "$DAEMON_RECORD" "$LAUNCHED_PID"; then
  echo "Daemon PID: $LAUNCHED_PID (recorded in $DAEMON_RECORD)"
else
  echo "WARNING: could not record the launched daemon's PID in $DAEMON_RECORD." >&2
  echo "         stop-ah-fs-snapshots-daemon.sh will refuse to stop an unrecorded daemon." >&2
fi

# Wait for daemon to be ready by polling with daemonctl ping
echo -n "Waiting for daemon to be ready ..."
for _ in {1..30}; do
  if "$CLI_BIN" --socket-path "$SOCKET_PATH" ping 2>/dev/null; then
    echo " ready"
    break
  fi
  sleep 1
done

# Final check that daemon is responding
if ! "$CLI_BIN" --socket-path "$SOCKET_PATH" ping 2>/dev/null; then
  echo
  echo "Timed out waiting for daemon; check sudo/logs"
  exit 1
fi

# ── Auto-mount ───────────────────────────────────────────────────────────────
if [ "$DO_MOUNT" = "0" ]; then
  echo "Skipping auto-mount (--skip-mount)."
  echo "AH filesystem snapshots daemon is running."
  exit 0
fi

# Platform detection - choose mount mode (FUSE on Linux, interpose on macOS)
AUTOMOUNT="${AGENTHARBORFS_FUSE_AUTOMOUNT:-1}"

# The daemon just started serves a mount point or interpose runtime
# directory only strictly beneath the caller's per-user root
# (`<base>/<uid>/`, `/run/agentharborfsd-users/<uid>/` for this root daemon), which
# it names and makes once it is up (`print-user-root`). Ask the daemon on
# $SOCKET_PATH, not the default socket: the mount point printed is beneath
# the root of the daemon this script started. The root and everything above
# what the daemon hands the caller are the daemon's, so nothing is made here.
# A daemon that predates per-user roots answers nothing: the former paths.
# `print-user-root`/`print-mount-point` name the real user's root (SUDO_UID)
# for the FUSE mount, which passes `--uid "$REAL_UID"`; the interpose mount
# names this process's uid, so its root is asked for without SUDO_UID.
USER_ROOT="$("$CLI_BIN" --socket-path "$SOCKET_PATH" print-user-root 2>/dev/null || true)"
SELF_USER_ROOT="$(env -u SUDO_UID -u SUDO_GID "$CLI_BIN" --socket-path "$SOCKET_PATH" print-user-root 2>/dev/null || true)"
if [ -n "${AGENTHARBORFS_FUSE_MOUNT_POINT:-}" ]; then
  MOUNT_POINT="$AGENTHARBORFS_FUSE_MOUNT_POINT"
else
  MOUNT_POINT="$("$CLI_BIN" --socket-path "$SOCKET_PATH" print-mount-point)"
fi

if [ -n "${AGENTHARBORFS_INTERPOSE_RUNTIME_DIR:-}" ]; then
  RUNTIME_INTERPOSE_DIR="$AGENTHARBORFS_INTERPOSE_RUNTIME_DIR"
elif [ -n "$SELF_USER_ROOT" ]; then
  RUNTIME_INTERPOSE_DIR="$SELF_USER_ROOT/interpose-sessions/start-script"
else
  RUNTIME_INTERPOSE_DIR="$RUNTIME_BASE/agentharborfs-interpose"
fi

# Make only what lies outside a per-user root (an explicit path, or the
# former location an older daemon serves).
under_user_root() {
  local path="$1"
  { [ -n "$USER_ROOT" ] && [[ "$path" == "$USER_ROOT"/* ]]; } ||
    { [ -n "$SELF_USER_ROOT" ] && [[ "$path" == "$SELF_USER_ROOT"/* ]]; }
}
under_user_root "$MOUNT_POINT" || mkdir -p "$(dirname "$MOUNT_POINT")"
under_user_root "$RUNTIME_INTERPOSE_DIR" || mkdir -p "$RUNTIME_INTERPOSE_DIR"
# `allow_other` is required for sandbox tests because the sandbox creates a user
# namespace with UID remapping. Without `allow_other`, the FUSE kernel module rejects
# access from the remapped UID. Requires `user_allow_other` in `/etc/fuse.conf`.
if [ "$OS_NAME" = "Linux" ]; then
  ALLOW_OTHER="${AGENTHARBORFS_FUSE_ALLOW_OTHER:-1}"
else
  ALLOW_OTHER="${AGENTHARBORFS_FUSE_ALLOW_OTHER:-0}"
fi
ALLOW_ROOT="${AGENTHARBORFS_FUSE_ALLOW_ROOT:-0}"
AUTO_UNMOUNT="${AGENTHARBORFS_FUSE_AUTO_UNMOUNT:-0}"
WRITEBACK="${AGENTHARBORFS_FUSE_WRITEBACK_CACHE:-0}"
BACKSTORE="${AGENTHARBORFS_FUSE_BACKSTORE:-in-memory}"
HOSTFS_ROOT="${AGENTHARBORFS_FUSE_HOSTFS_ROOT:-$REPO_ROOT/tmp/agentharborfs-hostfs}"
RAMDISK_MB="${AGENTHARBORFS_FUSE_RAMDISK_MB:-2048}"

if [ "$AUTOMOUNT" = "1" ]; then
  if [ "$OS_NAME" = "Linux" ]; then
    if ! prepare_mount_point_for_mount "$MOUNT_POINT"; then
      echo "Failed to prepare mount point $MOUNT_POINT for AgentHarborFS FUSE"
      exit 1
    fi
    [ "$BACKSTORE" = "hostfs" ] && mkdir -p "$HOSTFS_ROOT"
    echo "Requesting AgentHarborFS FUSE mount at $MOUNT_POINT via daemonctl..."
    MOUNT_CMD=("$CLI_BIN" --socket-path "$SOCKET_PATH" fuse mount --mount-point "$MOUNT_POINT")
    [ "$ALLOW_OTHER" = "1" ] && MOUNT_CMD+=(--allow-other)
    [ "$ALLOW_ROOT" = "1" ] && MOUNT_CMD+=(--allow-root)
    [ "$AUTO_UNMOUNT" = "1" ] && MOUNT_CMD+=(--auto-unmount)
    [ "$WRITEBACK" = "1" ] && MOUNT_CMD+=(--writeback-cache)
    MOUNT_CMD+=(--backstore "$BACKSTORE")
    case "$BACKSTORE" in
    hostfs) MOUNT_CMD+=(--hostfs-root "$HOSTFS_ROOT") ;;
    ramdisk) MOUNT_CMD+=(--ramdisk-size-mb "$RAMDISK_MB") ;;
    esac
    # The daemon attributes the new mount's virtual nodes (mount root,
    # /branches, etc.) to `request.uid`/`request.gid`.  When this script
    # is invoked via `sudo` (the agent-iteration drop-in) `id -u` is 0
    # and daemonctl's `default_uid()` heuristic falls through to root,
    # which makes the mount root unwritable for the real user.  Pass
    # the real user's uid/gid explicitly so the bench (running as the
    # real user) can create entries directly under the mount root.
    MOUNT_CMD+=(--uid "$REAL_UID" --gid "$REAL_GID")
    if ! "${MOUNT_CMD[@]}"; then
      echo "Daemon mount request failed; inspect the logs and rerun manually."
      exit 1
    fi

    # Only chown the mount point itself, not contents.
    echo "Ensuring $MOUNT_POINT is owned by $REAL_USER for test runs..."
    sudo chown "$REAL_USER:$REAL_GID" "$MOUNT_POINT" 2>/dev/null || true
  else
    echo "Requesting AgentHarborFS interpose mount via daemonctl..."
    MOUNT_CMD=("$CLI_BIN" --socket-path "$SOCKET_PATH" interpose mount --runtime-dir "$RUNTIME_INTERPOSE_DIR" --repo-root "${AGENTHARBORFS_REPO_ROOT:-$REPO_ROOT}")
    if ! "${MOUNT_CMD[@]}"; then
      echo "Daemon interpose mount request failed; inspect the logs and rerun manually."
      exit 1
    fi
    # Ensure runtime dir and socket are accessible to the invoking user for
    # CLI/tests. Under a per-user root the daemon already gave them to the
    # caller, and the directories above them must stay the daemon's.
    if ! under_user_root "$RUNTIME_INTERPOSE_DIR"; then
      sudo chown -R "$REAL_USER:$REAL_GID" "$RUNTIME_INTERPOSE_DIR" || true
    fi
  fi
fi

if [ "$OS_NAME" = "Linux" ]; then
  echo "AH filesystem snapshots daemon is running. Use ah-fs-snapshots-daemonctl to manage FUSE mounts."
else
  echo "AH filesystem snapshots daemon is running. Use ah-fs-snapshots-daemonctl to manage interpose mounts."
fi
