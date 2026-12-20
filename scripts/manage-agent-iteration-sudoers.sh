#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Manage a per-worktree sudoers drop-in that lets the developer (or a coding
# agent acting for them) start, stop and restart this worktree's
# AgentHarborFS test snapshots daemon without typing a password. Used by
# `just enable-agent-iteration-on-daemon` / `just disable-agent-iteration-on-daemon`.
#
#   enable     install root-owned copies and the drop-in (asks for the password)
#   disable    remove the drop-in, then the root-owned copies (alias: uninstall)
#   disable ID     the same for the worktree whose workspace identifier is ID
#   disable --all  the same for every worktree on this host
#   render     print the drop-in `enable` would install; changes nothing
#   render-wrapper  print the wrapper `enable` would install; changes nothing
#
# `disable` with no argument asks this worktree's daemonctl for the workspace
# identifier; `disable ID` and `disable --all` need no daemon build. `enable`
# and `disable` then warn about every ah-agent-iteration-* and ah-bpf-debug-*
# drop-in on the host that an earlier version of the installers wrote
# (ah_warn_stale_drop_ins): those name scripts in a checkout, and replacing
# one worktree's drop-in leaves the others in place.
#
# What the drop-in may name
# -------------------------
# A NOPASSWD rule must never name a file the developer can write. The daemon
# scripts and binaries in the checkout and its build directory are such files:
# any process running as the developer could edit
# scripts/start-ah-fs-snapshots-daemon.sh (or a library it sources, or the
# daemon it launches) and then run it as root with `sudo -n`. So `enable`
# copies what the lifecycle needs into a root-owned directory,
#
#   /usr/local/libexec/agent-harbor/iteration-<workspace-id>/
#     ah-iteration-daemon      generated wrapper, the only command the rule names
#     scripts/...              start/stop scripts and every file they source
#     target/release/...       the daemon, daemonctl and FUSE host binaries
#     SHA256SUMS               content hashes taken at install
#
# root:root, directories 0755, and the rule names that wrapper with exactly
# one fixed argument each: `start`, `stop`, `restart`. The wrapper sets a fixed
# root PATH, pins this worktree's socket, runtime and log paths and root's
# state directory, and runs the copies with `--no-build` under `env -i`: they
# get the variables the wrapper sets and the identity sudo sets (HOME, USER,
# LOGNAME, SUDO_UID, SUDO_GID, SUDO_USER) and nothing else, whatever the
# host's sudoers lets through (env_keep, `!env_reset`). The rule keeps no
# variable either (no env_keep). Daemon settings (AH_DAEMON_LOG_LEVEL,
# AGENTHARBORFS_FUSE_PASSTHROUGH, ...) are read from the environment of
# `enable` and pinned in the wrapper.
#
# Before any root step, `enable` checks the drop-in it rendered with
# scripts/check_sudoers_dropins.py and `visudo -cf` (ah_check_drop_in_text).
# The checkout path is the one free text in it (a comment); a path holding a
# control character is refused (ah_sudoers_comment_text_ok), since a newline
# would start a sudoers line of the path's choosing.
#
# Root's state stays out of the developer's reach
# -----------------------------------------------
# The socket, runtime and log paths are in the developer's own directories,
# so the copies, running as root, never read, write or signal anything by a
# path there: the launch records root trusts live in
#
#   /run/agentharborfsd-iteration/<workspace-id>/   (root:root 0755)
#
# (AH_ITERATION_STATE_DIR, created and checked by the copies), every step on
# a developer path runs as the developer, and stop signals a recorded PID only
# while it is a root process running the installed daemon binary. See
# scripts/lib/recorded-daemon-process.sh and the start/stop scripts.
#
# Not yet a security boundary
# ---------------------------
# The scripts no longer hand root to the developer, but the root daemon they
# start still does, through its own socket API, which the developer can reach:
# a FUSE mount request for any mount point makes it chown that directory
# (/etc, say) to the requester, and a FUSE runtime directory swapped for a
# symlink makes it chmod/chown the target. Until the daemon confines mount
# points and runtime directories in dev mode too, this drop-in still gives
# every process running as the developer passwordless root; `enable` says so.
# issues/2026-12-11-the-root-test-snapshots-daemon-writes-and-mounts-at-paths-in-the-developers-directories.org
#
# The cost: a rebuilt daemon reaches the root daemon only after `enable` runs
# again, with a password (the approval of that build). This matches the
# operator's decision on the daemon-development rule
# (issues/2026-11-30-the-daemon-development-sudoers-rule-grants-passwordless-root-through-a-binary-path-the-developers-own-build-writes.org).
#
# The drop-in and install directory names embed the worktree identifier (the
# one in the daemon's socket path, e.g. `main-9bb84e3e`), so worktrees keep
# independent rules. scripts/check_sudoers_dropins.py checks what `render`
# prints (scripts/test_check_sudoers_dropins.py).

set -euo pipefail

# This script manages the sudoers drop-in of this checkout's per-worktree test
# snapshots daemon, so it resolves that daemon's socket: the dev shell does not
# select it (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
ACTION="${1:-}"
CHECKER="$SCRIPT_DIR/check_sudoers_dropins.py"

# shellcheck source=lib/root-owned-install.sh
source "$SCRIPT_DIR/lib/root-owned-install.sh"

usage() {
  echo "Usage: $0 {enable|render|render-wrapper}" >&2
  echo "       $0 {disable|uninstall} [<workspace-id>|--all]" >&2
  exit 64
}

case "$ACTION" in
enable | render | render-wrapper) ;;
disable | uninstall) [ $# -le 2 ] || usage ;;
*) usage ;;
esac

# Name the worktree whose workspace identifier is ID: the drop-in, the install
# directory, the wrapper and the rule's alias.
use_workspace() {
  WORKSPACE_ID="$1"
  if ! ah_sudoers_word_ok "$WORKSPACE_ID"; then
    printf 'ERROR: cannot use workspace identifier %q in a sudoers file name or rule.\n' "$WORKSPACE_ID" >&2
    exit 1
  fi
  DROP_IN="$AH_SUDOERS_DIR/ah-agent-iteration-$WORKSPACE_ID"
  INSTALL_DIR="$AH_ROOT_INSTALL_PREFIX/iteration-$WORKSPACE_ID"
  WRAPPER="$INSTALL_DIR/ah-iteration-daemon"
  # Sudoers `Cmnd_Alias` identifiers must be upper-case letters, digits and
  # underscores, starting with a letter.
  WORKSPACE_ID_ALIAS="$(printf '%s' "$WORKSPACE_ID" | tr -c '[:alnum:]' '_' | tr '[:lower:]' '[:upper:]')"
  ALIAS="AH_ITER_${WORKSPACE_ID_ALIAS}"
}

# Name this worktree. Its workspace identifier is the directory component just
# before the socket's basename
# (/run/user/1000/agentharborfsd/<identifier>/ah-fs-snapshots-daemon), so we
# and the daemon agree on it; daemonctl, which the Just recipe builds, prints
# that path. daemonctl runs as the developer here.
use_this_worktree() {
  local candidate
  DAEMONCTL=""
  for candidate in "$TARGET_ROOT/release/ah-fs-snapshots-daemonctl" "$TARGET_ROOT/debug/ah-fs-snapshots-daemonctl"; do
    if [[ -x "$candidate" ]]; then
      DAEMONCTL="$candidate"
      break
    fi
  done
  if [[ -z "$DAEMONCTL" ]]; then
    echo "ERROR: ah-fs-snapshots-daemonctl binary not found in target/release or target/debug." >&2
    echo "       Run: cargo build --release -p ah-fs-snapshots-daemon" >&2
    if [ "$ACTION" != enable ]; then
      echo "       To remove a drop-in without the build, name its workspace identifier" >&2
      echo "       (the <id> in $AH_SUDOERS_DIR/ah-agent-iteration-<id>): $0 disable <id>, or --all." >&2
    fi
    exit 1
  fi
  SOCKET_PATH="$(env -u AH_FS_SNAPSHOTS_DAEMON_SOCKET "$DAEMONCTL" print-socket-path)"
  use_workspace "$(basename "$(dirname "$SOCKET_PATH")")"
}

# The account the rule is for. SUDO_USER is set by sudo itself; otherwise ask
# the kernel, not $USER, which the caller's environment could set to ALL.
use_this_user() {
  USER_NAME="${SUDO_USER:-$(id -un)}"
  USER_UID="${SUDO_UID:-$(id -u)}"
  if ! ah_sudoers_word_ok "$USER_NAME" || [ "$USER_NAME" = "root" ]; then
    echo "ERROR: refusing to write a sudoers rule for user '$USER_NAME'." >&2
    exit 1
  fi
}

render_drop_in() {
  # The checkout path is the one free text in the drop-in (a comment line).
  ah_sudoers_comment_text_ok "the checkout path" "$REPO_ROOT" || return 1
  cat <<EOF
# Managed by 'just enable-agent-iteration-on-daemon' for worktree:
#     $REPO_ROOT
# Workspace identifier: $WORKSPACE_ID
# Remove with 'just disable-agent-iteration-on-daemon'.
#
# Grants $USER_NAME passwordless start, stop and restart of this worktree's
# test snapshots daemon through a root-owned wrapper and root-owned copies of
# the lifecycle scripts and daemon binaries in $INSTALL_DIR
# (hashes in its SHA256SUMS). Nothing in the checkout or its build directory
# runs as root through this rule, each command takes exactly the one argument
# listed, and no environment variable is kept.
Cmnd_Alias $ALIAS = $WRAPPER start, $WRAPPER stop, $WRAPPER restart
$USER_NAME ALL=(root) NOPASSWD: $ALIAS
EOF
}

# The files the start and stop scripts source, relative to scripts/. They run
# as root from the install directory, so every one of them is copied: none may
# be read from the checkout.
sourced_script_files() {
  local script
  for script in start-ah-fs-snapshots-daemon.sh stop-ah-fs-snapshots-daemon.sh; do
    printf '%s\n' "$script"
    # shellcheck disable=SC2016 # matches the literal text `$SCRIPT_DIR`.
    grep -oE '^[[:space:]]*(source|\.) "\$SCRIPT_DIR/[A-Za-z0-9_./-]+"' "$SCRIPT_DIR/$script" |
      sed -E 's/.*"\$SCRIPT_DIR\/([^"]+)"/\1/'
  done | sort -u
}

# Daemon binaries the root daemon runs (the FUSE host and, on macOS, the
# interpose daemon are its children).
REQUIRED_BINARIES=(ah-fs-snapshots-daemon ah-fs-snapshots-daemonctl agentharborfs-fuse-host)
OPTIONAL_BINARIES=(agentharborfs-daemon)

# Settings the start script reads from the environment. sudo drops them, so the
# values present when `enable` runs are pinned in the wrapper.
PINNED_SETTINGS=(
  AH_DAEMON_LOG_LEVEL AH_DAEMON_RUST_LOG AH_ZFS_NATIVE_PARENT
  AGENTHARBORFS_FUSE_PASSTHROUGH AGENTHARBORFS_FUSE_PROFILE_OPS_FILE
  AGENTHARBORFS_FUSE_BACKSTORE AGENTHARBORFS_HOSTFS_HANDLE_CACHE
)

# Succeed when DIR is absolute and neither it nor its physical path (as far
# as it exists) is inside the checkout or $HOME.
hostfs_root_ok() {
  local dir="$1" existing physical forbidden path
  case "$dir" in
  /*) ;;
  *) return 1 ;;
  esac
  existing="$dir"
  while [ ! -d "$existing" ]; do
    existing="${existing%/*}"
    [ -n "$existing" ] || existing="/"
  done
  physical="$(cd -P -- "$existing" && pwd -P)${dir#"$existing"}"
  for forbidden in "$REPO_ROOT" "${HOME:-}"; do
    [ -n "$forbidden" ] || continue
    for path in "$dir" "$physical"; do
      case "$path/" in
      "${forbidden%/}"/*) return 1 ;;
      esac
    done
    forbidden="$(cd -P -- "$forbidden" 2>/dev/null && pwd -P)" || continue
    case "$physical/" in
    "${forbidden%/}"/*) return 1 ;;
    esac
  done
  return 0
}

render_wrapper() {
  local root_bash="$1" root_path="$2" root_env="$3"
  local fuse_runtime_dir log_dir mount_point hostfs_root name
  local state_dir
  # The variables the copies get (see the end of the wrapper): the wrapper's
  # own, then the identity sudo sets.
  local -a passed=(PATH CARGO_TARGET_DIR AGENTHARBORFS_FUSE_HOST_BIN AGENTHARBORFS_INTERPOSE_DAEMON_BIN
    AH_ITERATION_SOCKET_PATH AH_ITERATION_STATE_DIR AGENTHARBORFS_FUSE_RUNTIME_DIR AH_FS_SNAPSHOTS_LOG_DIR
    AGENTHARBORFS_FUSE_MOUNT_POINT AGENTHARBORFS_REPO_ROOT)
  fuse_runtime_dir="$("$DAEMONCTL" print-fuse-runtime-dir)"
  log_dir="$("$DAEMONCTL" print-log-dir)"
  mount_point="$("$DAEMONCTL" print-mount-point)"
  state_dir="$(ah_root_state_dir_for_workspace "$WORKSPACE_ID")"
  # The hostfs backstore's root is where the root FUSE host keeps the mount's
  # files. Inside the checkout or $HOME (the default is the checkout's tmp/),
  # every process running as the developer could change what root serves
  # there, so `enable` refuses such a root; with any other backstore none is
  # pinned.
  hostfs_root=""
  if [ "${AGENTHARBORFS_FUSE_BACKSTORE:-}" = "hostfs" ]; then
    hostfs_root="${AGENTHARBORFS_FUSE_HOSTFS_ROOT:-$REPO_ROOT/tmp/agentharborfs-hostfs}"
    if ! hostfs_root_ok "$hostfs_root"; then
      echo "ERROR: AGENTHARBORFS_FUSE_HOSTFS_ROOT=$hostfs_root is not an absolute path outside the checkout ($REPO_ROOT) and \$HOME ($HOME)." >&2
      echo "       Pre-create a directory outside both that you can write, e.g." >&2
      echo "         sudo install -d -o $USER_NAME -m 0700 /var/lib/agent-harbor-hostfs-$WORKSPACE_ID" >&2
      echo "       (the root start script creates the hostfs root as you, so it cannot create one there itself)," >&2
      echo "       set AGENTHARBORFS_FUSE_HOSTFS_ROOT to it and rerun." >&2
      return 1
    fi
  fi

  printf '#!%s\n' "$root_bash"
  cat <<'EOF'
# Generated by scripts/manage-agent-iteration-sudoers.sh. Root-owned copy:
# reinstall with `just enable-agent-iteration-on-daemon`, never edit in place.
#
# The only command the worktree's ah-agent-iteration sudoers drop-in names.
# Runs the root-owned copies next to it with a fixed PATH and the worktree's
# paths pinned below, under `env -i`: nothing is taken from the caller's
# environment (but the identity sudo sets), PATH or working directory.
set -euo pipefail
umask 022
cd /
EOF
  printf 'PATH=%q\nexport PATH\n' "$root_path"
  printf 'INSTALL_DIR=%q\n' "$INSTALL_DIR"
  printf 'ROOT_BASH=%q\n' "$root_bash"
  printf 'ROOT_ENV=%q\n' "$root_env"
  printf 'EXPECTED_SUDO_UID=%q\n' "$USER_UID"
  cat <<'EOF'
if [ -n "${SUDO_UID:-}" ] && [ "$SUDO_UID" != "$EXPECTED_SUDO_UID" ]; then
  echo "ah-iteration-daemon: installed for uid $EXPECTED_SUDO_UID, invoked by uid $SUDO_UID" >&2
  exit 1
fi
export CARGO_TARGET_DIR="$INSTALL_DIR/target"
export AGENTHARBORFS_FUSE_HOST_BIN="$INSTALL_DIR/target/release/agentharborfs-fuse-host"
export AGENTHARBORFS_INTERPOSE_DAEMON_BIN="$INSTALL_DIR/target/release/agentharborfs-daemon"
EOF
  printf 'export AH_ITERATION_SOCKET_PATH=%q\n' "$SOCKET_PATH"
  printf 'export AH_ITERATION_STATE_DIR=%q\n' "$state_dir"
  printf 'export AGENTHARBORFS_FUSE_RUNTIME_DIR=%q\n' "$fuse_runtime_dir"
  printf 'export AH_FS_SNAPSHOTS_LOG_DIR=%q\n' "$log_dir"
  printf 'export AGENTHARBORFS_FUSE_MOUNT_POINT=%q\n' "$mount_point"
  if [ -n "$hostfs_root" ]; then
    printf 'export AGENTHARBORFS_FUSE_HOSTFS_ROOT=%q\n' "$hostfs_root"
    passed+=(AGENTHARBORFS_FUSE_HOSTFS_ROOT)
  fi
  printf 'export AGENTHARBORFS_REPO_ROOT=%q\n' "$REPO_ROOT"
  for name in "${PINNED_SETTINGS[@]}"; do
    if [ -n "${!name:-}" ]; then
      printf 'export %s=%q\n' "$name" "${!name}"
      passed+=("$name")
    fi
  done
  passed+=(HOME USER LOGNAME SUDO_UID SUDO_GID SUDO_USER)
  cat <<'EOF'
# The copies get the variables set above and the identity sudo set, and
# nothing else: `env -i` drops whatever else reached this shell, such as a
# variable the host's sudoers keeps (env_keep, `!env_reset`).
RUN_ENV=()
EOF
  printf 'for name in %s; do
' "${passed[*]}"
  cat <<'EOF'
  if [ -n "${!name+set}" ]; then
    RUN_ENV+=("$name=${!name}")
  fi
done
SCRIPTS="$INSTALL_DIR/scripts"
case "$#:${1:-}" in
1:start) exec "$ROOT_ENV" -i "${RUN_ENV[@]}" "$ROOT_BASH" "$SCRIPTS/start-ah-fs-snapshots-daemon.sh" --no-build ;;
1:stop) exec "$ROOT_ENV" -i "${RUN_ENV[@]}" "$ROOT_BASH" "$SCRIPTS/stop-ah-fs-snapshots-daemon.sh" ;;
1:restart)
  "$ROOT_ENV" -i "${RUN_ENV[@]}" "$ROOT_BASH" "$SCRIPTS/stop-ah-fs-snapshots-daemon.sh" || true
  exec "$ROOT_ENV" -i "${RUN_ENV[@]}" "$ROOT_BASH" "$SCRIPTS/start-ah-fs-snapshots-daemon.sh" --no-build
  ;;
*)
  echo "Usage: $0 {start|stop|restart}" >&2
  exit 64
  ;;
esac
EOF
}

enable() {
  local rel bin src loaded=0
  # The rule first: render it and check it before anything else happens.
  DROP_IN_TEXT="$(render_drop_in)" || exit 1
  ah_check_drop_in_text "$CHECKER" "$REPO_ROOT" "$DROP_IN_TEXT" || exit 1

  ah_resolve_wrapper_tools || exit 1

  # What the install directory holds: "<destination>|<mode>|<source>".
  local -a entries=()
  while IFS= read -r rel; do
    [ -f "$SCRIPT_DIR/$rel" ] || {
      echo "ERROR: $SCRIPT_DIR/$rel (sourced by the daemon scripts) is missing." >&2
      exit 1
    }
    entries+=("scripts/$rel|0644|$SCRIPT_DIR/$rel")
  done < <(sourced_script_files)
  for bin in "${REQUIRED_BINARIES[@]}" "${OPTIONAL_BINARIES[@]}"; do
    src="$TARGET_ROOT/release/$bin"
    if [ -x "$src" ]; then
      entries+=("target/release/$bin|0755|$src")
    elif [[ " ${REQUIRED_BINARIES[*]} " == *" $bin "* ]]; then
      echo "ERROR: $src not found; 'just enable-agent-iteration-on-daemon' builds it first." >&2
      exit 1
    fi
  done
  # shellcheck disable=SC2034 # read as var:WRAPPER_TEXT by ah_install_root_owned_tree.
  WRAPPER_TEXT="$(render_wrapper "$AH_WRAPPER_BASH" "$AH_WRAPPER_PATH" "$AH_WRAPPER_ENV")"
  entries+=("ah-iteration-daemon|0755|var:WRAPPER_TEXT")

  # Replace any earlier install: drop-in out first, copies next, drop-in last.
  ah_uninstall_root_owned "$DROP_IN" "$INSTALL_DIR"
  ah_install_root_owned_tree "$INSTALL_DIR" "${entries[@]}"
  ah_install_sudoers_drop_in "$DROP_IN" "$DROP_IN_TEXT"

  echo
  echo "Installed: $DROP_IN"
  echo "Root-owned copies: $INSTALL_DIR (hashes in SHA256SUMS)"
  echo
  echo "Granted commands (run these without password prompt):"
  echo "  sudo $WRAPPER start"
  echo "  sudo $WRAPPER stop"
  echo "  sudo $WRAPPER restart"
  echo
  echo "WARNING: this is not yet a security boundary. Until the root daemon confines"
  echo "         the mount points and runtime directories its socket API accepts, any"
  echo "         process running as $USER_NAME can still get root through the daemon this"
  echo "         starts (issues/2026-12-11-the-root-test-snapshots-daemon-writes-and-mounts-at-paths-in-the-developers-directories.org)."
  echo
  echo "They run the daemon build installed now. After rebuilding the daemon,"
  echo "run 'just enable-agent-iteration-on-daemon' again to install the new build."
  echo
  ah_report_drop_in_loaded "$DROP_IN" "$WRAPPER" || loaded=$?
  ah_warn_stale_drop_ins "$CHECKER" || true
  return "$loaded"
}

# disable [ID|--all]: remove this worktree's drop-in and copies, worktree ID's,
# or every worktree's; then warn about stale drop-ins of either kind.
disable() {
  local rc=0
  case "${1:-}" in
  "")
    use_this_worktree
    ah_uninstall_root_owned "$DROP_IN" "$INSTALL_DIR" || rc=$?
    ;;
  --all) ah_uninstall_all_root_owned ah-agent-iteration- iteration- || rc=$? ;;
  -*) usage ;;
  *)
    use_workspace "$1"
    ah_uninstall_root_owned "$DROP_IN" "$INSTALL_DIR" || rc=$?
    ;;
  esac
  ah_warn_stale_drop_ins "$CHECKER" || true
  return "$rc"
}

case "$ACTION" in
render)
  use_this_worktree
  use_this_user
  render_drop_in
  ;;
render-wrapper)
  use_this_worktree
  use_this_user
  ah_resolve_wrapper_tools || exit 1
  render_wrapper "$AH_WRAPPER_BASH" "$AH_WRAPPER_PATH" "$AH_WRAPPER_ENV"
  ;;
enable)
  use_this_worktree
  use_this_user
  enable
  ;;
disable | uninstall) disable "${2:-}" ;;
esac
