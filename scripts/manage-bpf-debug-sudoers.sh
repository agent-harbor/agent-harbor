#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Manage a per-worktree sudoers drop-in that lets the developer (or a coding
# agent acting for them) attach kprobes to the FUSE code paths of the running
# `agentharborfs-fuse-host` and read the kernel log without typing a password.
# Used by `just enable-bpf-debug-on-daemon` / `just disable-bpf-debug-on-daemon`.
#
#   enable     install the root-owned helper and the drop-in (asks for the password)
#   disable    remove the drop-in, then the helper (alias: uninstall)
#   disable ID     the same for the worktree whose workspace identifier is ID
#   disable --all  the same for every worktree on this host
#   render     print the drop-in `enable` would install; changes nothing
#   render-wrapper  print the wrapper `enable` would install; changes nothing
#
# `disable` with no argument asks this worktree's daemonctl for the workspace
# identifier; `disable ID` and `disable --all` need no daemon build. `enable`
# and `disable` then warn about every ah-bpf-debug-* and ah-agent-iteration-*
# drop-in on the host that an earlier version of the installers wrote
# (ah_warn_stale_drop_ins): the earlier BPF drop-in granted perf, bpftrace,
# bpftool, trace-cmd, cat and ls with open arguments, and replacing one
# worktree's drop-in leaves the others in place. Before any root step,
# `enable` checks the drop-in it rendered with scripts/check_sudoers_dropins.py
# and `visudo -cf`, and a checkout path holding a control character is
# refused (it goes into a comment line, where a newline would start a sudoers
# line of the path's choosing).
#
# What it grants, and what it does not
# ------------------------------------
# - A root-owned copy of scripts/ah-tracefs-kprobe.sh, installed with a
#   generated wrapper in /usr/local/libexec/agent-harbor/bpf-debug-<id>/
#   (root:root, 0755, hashes in SHA256SUMS), for its subcommands only:
#   `list`, `pipe`, `install`, `enable`, `disable`, `remove`. The wrapper
#   runs the helper under `env -i` with a fixed PATH and nothing else. The
#   helper accepts probes on an allowlist of FUSE functions only, and records
#   only registers, return values and the task name; it cannot dereference
#   memory.
# - `dmesg` with no arguments, from a root-owned system directory.
#
# Nothing else. In particular no `cat` or `ls` (with open arguments they read
# any file as root, /etc/shadow included) and no `bpftrace`, `perf`, `bpftool`
# or `trace-cmd`: with open arguments each one runs commands as root (`perf
# record -- /bin/sh`, `trace-cmd record <cmd>`), reads any file (bpftrace's
# `cat()`) or loads arbitrary BPF programs, so a NOPASSWD rule for them is a
# NOPASSWD root shell. Run them with an interactive `sudo` when an
# investigation needs them. Nothing in the checkout runs as root through this
# rule, and it keeps no environment variable. Complementary to the
# agent-iteration drop-in (scripts/manage-agent-iteration-sudoers.sh), which
# restarts the daemon; see docs/contributors/how-to-debug-fuse-passthrough.md.
#
# What it still discloses
# -----------------------
# It is a debugging grant, for the length of an investigation: through it,
# every process running as the developer can
# - read kernel addresses: the helper accepts `$argN` and `$retval` with an
#   integer type (`$arg1:x64`), and the allowlisted functions take or return
#   pointers, so the trace shows kernel addresses, which defeats KASLR;
# - watch other users: `pipe` reads /sys/kernel/tracing/trace_pipe, the
#   system-wide buffer: every event enabled there (by any tracing session,
#   not only these probes) with the name and PID of the task that hit it,
#   other users' processes included. The read consumes the events, so any
#   other reader of the buffer loses them;
# - see and change other kprobes: `list` prints all of kprobe_events, and
#   `enable`, `disable` and `remove` take any name in the shared `kprobes`
#   group, so they can switch off or delete another user's probe;
# - read the whole kernel log: `dmesg` runs as root, so kernel.dmesg_restrict,
#   which keeps the log from unprivileged users (other users' crashes, audit
#   records when no audit daemon runs, kernel addresses), does not apply.
# The drop-in's comment and `enable` say so; remove the grant when done.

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
# directory, the helper and the rule's alias.
use_workspace() {
  WORKSPACE_ID="$1"
  if ! ah_sudoers_word_ok "$WORKSPACE_ID"; then
    printf 'ERROR: cannot use workspace identifier %q in a sudoers file name or rule.\n' "$WORKSPACE_ID" >&2
    exit 1
  fi
  DROP_IN="$AH_SUDOERS_DIR/ah-bpf-debug-$WORKSPACE_ID"
  INSTALL_DIR="$AH_ROOT_INSTALL_PREFIX/bpf-debug-$WORKSPACE_ID"
  KPROBE="$INSTALL_DIR/ah-tracefs-kprobe"
  WORKSPACE_ID_ALIAS="$(printf '%s' "$WORKSPACE_ID" | tr -c '[:alnum:]' '_' | tr '[:lower:]' '[:upper:]')"
  ALIAS="AH_BPF_${WORKSPACE_ID_ALIAS}"
}

# Name this worktree, by the workspace identifier in the socket path this
# worktree's daemonctl (built by the Just recipe) prints.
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
      echo "       (the <id> in $AH_SUDOERS_DIR/ah-bpf-debug-<id>): $0 disable <id>, or --all." >&2
    fi
    exit 1
  fi
  SOCKET_PATH="$(env -u AH_FS_SNAPSHOTS_DAEMON_SOCKET "$DAEMONCTL" print-socket-path)"
  use_workspace "$(basename "$(dirname "$SOCKET_PATH")")"
}

# SUDO_USER is set by sudo itself; otherwise ask the kernel, not $USER.
use_this_user() {
  USER_NAME="${SUDO_USER:-$(id -un)}"
  if ! ah_sudoers_word_ok "$USER_NAME" || [ "$USER_NAME" = "root" ]; then
    echo "ERROR: refusing to write a sudoers rule for user '$USER_NAME'." >&2
    exit 1
  fi
}

# dmesg from a root-owned system directory, or nothing when there is none.
DMESG="$(ah_resolve_root_tool dmesg || true)"

render_drop_in() {
  # The checkout path is the one free text in the drop-in (a comment line).
  ah_sudoers_comment_text_ok "the checkout path" "$REPO_ROOT" || return 1
  local commands="$KPROBE list, $KPROBE pipe, $KPROBE install *, $KPROBE enable *, $KPROBE disable *, $KPROBE remove *"
  if [ -n "$DMESG" ]; then
    commands="$commands, $DMESG \"\""
  fi
  cat <<EOF
# Managed by 'just enable-bpf-debug-on-daemon' for worktree:
#     $REPO_ROOT
# Workspace identifier: $WORKSPACE_ID
# Remove with 'just disable-bpf-debug-on-daemon'.
#
# Grants $USER_NAME passwordless use of a root-owned kprobe helper
# ($INSTALL_DIR, hashes in its SHA256SUMS), limited to its subcommands and to
# probes on allowlisted FUSE functions that read no memory, and of dmesg
# without arguments. No general-purpose tool (shell, interpreter, file reader,
# bpftrace, perf, bpftool, trace-cmd) and no file in the checkout runs as root
# through this rule, and no environment variable is kept.
#
# It is a debugging grant: remove it when done. Through it, every process
# running as $USER_NAME can still
# - read kernel addresses: a probe may record a pointer argument or return
#   value as an integer, which defeats KASLR;
# - watch other users: 'pipe' reads the system-wide trace buffer, every
#   enabled event with the name and PID of the task that hit it (other
#   users' processes, and events other tracing enabled), and drains it, so
#   any other reader loses those events;
# - see and change other kprobes: 'list' prints every kprobe on the host,
#   and 'enable', 'disable' and 'remove' act on any kprobe of the shared
#   kprobes group by name;
# - read the whole kernel log: dmesg runs as root, so kernel.dmesg_restrict
#   does not apply.
Cmnd_Alias $ALIAS = $commands
$USER_NAME ALL=(root) NOPASSWD: $ALIAS
EOF
}

render_wrapper() {
  local root_bash="$1" root_path="$2" root_env="$3"
  printf '#!%s\n' "$root_bash"
  cat <<'EOF'
# Generated by scripts/manage-bpf-debug-sudoers.sh. Root-owned copy:
# reinstall with `just enable-bpf-debug-on-daemon`, never edit in place.
#
# Runs the root-owned copy of ah-tracefs-kprobe.sh next to it under `env -i`
# with a fixed PATH and no other variable; the helper validates every
# argument.
set -euo pipefail
umask 022
cd /
EOF
  printf 'PATH=%q\nexport PATH\n' "$root_path"
  printf 'exec %q -i PATH=%q %q %q "$@"\n' "$root_env" "$root_path" "$root_bash" "$INSTALL_DIR/ah-tracefs-kprobe.sh"
}

enable() {
  local loaded=0
  # The rule first: render it and check it before anything else happens.
  DROP_IN_TEXT="$(render_drop_in)" || exit 1
  ah_check_drop_in_text "$CHECKER" "$REPO_ROOT" "$DROP_IN_TEXT" || exit 1

  ah_resolve_wrapper_tools || exit 1
  # shellcheck disable=SC2034 # read as var:WRAPPER_TEXT by ah_install_root_owned_tree.
  WRAPPER_TEXT="$(render_wrapper "$AH_WRAPPER_BASH" "$AH_WRAPPER_PATH" "$AH_WRAPPER_ENV")"

  ah_uninstall_root_owned "$DROP_IN" "$INSTALL_DIR"
  ah_install_root_owned_tree "$INSTALL_DIR" \
    "ah-tracefs-kprobe.sh|0644|$SCRIPT_DIR/ah-tracefs-kprobe.sh" \
    "ah-tracefs-kprobe|0755|var:WRAPPER_TEXT"
  ah_install_sudoers_drop_in "$DROP_IN" "$DROP_IN_TEXT"

  echo
  echo "Installed: $DROP_IN"
  echo "Root-owned copies: $INSTALL_DIR (hashes in SHA256SUMS)"
  echo
  echo "Granted commands (run these without password prompt):"
  echo "  sudo $KPROBE {list|pipe|install NAME DEF|enable NAME|disable NAME|remove NAME}"
  [ -n "$DMESG" ] && echo "  sudo $DMESG"
  echo
  echo "bpftrace, perf, bpftool and trace-cmd are not granted; run them with an"
  echo "interactive sudo."
  echo
  echo "While it is installed, every process running as $USER_NAME can read kernel"
  echo "addresses (pointers recorded as integers defeat KASLR), the system-wide trace"
  echo "buffer (other users' tasks; 'pipe' drains it) and the whole kernel log (dmesg"
  echo "as root ignores kernel.dmesg_restrict), and disable or remove any kprobe by"
  echo "name. Remove it when done: just disable-bpf-debug-on-daemon"
  echo
  ah_report_drop_in_loaded "$DROP_IN" "$KPROBE" || loaded=$?
  ah_warn_stale_drop_ins "$CHECKER" || true
  return "$loaded"
}

# disable [ID|--all]: remove this worktree's drop-in and helper, worktree ID's,
# or every worktree's; then warn about stale drop-ins of either kind.
disable() {
  local rc=0
  case "${1:-}" in
  "")
    use_this_worktree
    ah_uninstall_root_owned "$DROP_IN" "$INSTALL_DIR" || rc=$?
    ;;
  --all) ah_uninstall_all_root_owned ah-bpf-debug- bpf-debug- || rc=$? ;;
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
