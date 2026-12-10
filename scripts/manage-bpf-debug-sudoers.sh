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
#   render     print the drop-in `enable` would install; changes nothing
#
# What it grants, and what it does not
# ------------------------------------
# - A root-owned copy of scripts/ah-tracefs-kprobe.sh, installed with a
#   generated wrapper in /usr/local/libexec/agent-harbor/bpf-debug-<id>/
#   (root:root, 0755, hashes in SHA256SUMS), for its subcommands only:
#   `list`, `pipe`, `install`, `enable`, `disable`, `remove`. The helper
#   accepts probes on an allowlist of FUSE functions only, and records only
#   registers, return values and the task name; it cannot dereference memory.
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

set -euo pipefail

# This script manages the sudoers drop-in of this checkout's per-worktree test
# snapshots daemon, so it resolves that daemon's socket: the dev shell does not
# select it (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
ACTION="${1:-}"

# shellcheck source=lib/root-owned-install.sh
source "$SCRIPT_DIR/lib/root-owned-install.sh"

case "$ACTION" in
enable | disable | uninstall | render) ;;
*)
  echo "Usage: $0 {enable|disable|uninstall|render}" >&2
  exit 64
  ;;
esac

# Locate daemonctl for workspace-identifier derivation.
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
  exit 1
fi

SOCKET_PATH="$(env -u AH_FS_SNAPSHOTS_DAEMON_SOCKET "$DAEMONCTL" print-socket-path)"
WORKSPACE_ID="$(basename "$(dirname "$SOCKET_PATH")")"
if ! ah_sudoers_word_ok "$WORKSPACE_ID"; then
  echo "ERROR: cannot use workspace identifier '$WORKSPACE_ID' (from socket path $SOCKET_PATH) in a sudoers rule." >&2
  exit 1
fi

# SUDO_USER is set by sudo itself; otherwise ask the kernel, not $USER.
USER_NAME="${SUDO_USER:-$(id -un)}"
if ! ah_sudoers_word_ok "$USER_NAME" || [ "$USER_NAME" = "root" ]; then
  echo "ERROR: refusing to write a sudoers rule for user '$USER_NAME'." >&2
  exit 1
fi

DROP_IN="/etc/sudoers.d/ah-bpf-debug-$WORKSPACE_ID"
INSTALL_DIR="$AH_ROOT_INSTALL_PREFIX/bpf-debug-$WORKSPACE_ID"
KPROBE="$INSTALL_DIR/ah-tracefs-kprobe"
WORKSPACE_ID_ALIAS="$(printf '%s' "$WORKSPACE_ID" | tr -c '[:alnum:]' '_' | tr '[:lower:]' '[:upper:]')"
ALIAS="AH_BPF_${WORKSPACE_ID_ALIAS}"

# dmesg from a root-owned system directory, or nothing when there is none.
DMESG="$(ah_resolve_root_tool dmesg || true)"

render_drop_in() {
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
Cmnd_Alias $ALIAS = $commands
$USER_NAME ALL=(root) NOPASSWD: $ALIAS
EOF
}

render_wrapper() {
  local root_bash="$1" root_path="$2"
  printf '#!%s\n' "$root_bash"
  cat <<'EOF'
# Generated by scripts/manage-bpf-debug-sudoers.sh. Root-owned copy:
# reinstall with `just enable-bpf-debug-on-daemon`, never edit in place.
#
# Runs the root-owned copy of ah-tracefs-kprobe.sh next to it with a fixed
# PATH; the helper validates every argument.
set -euo pipefail
umask 022
cd /
EOF
  printf 'PATH=%q\nexport PATH\n' "$root_path"
  printf 'exec %q %q "$@"\n' "$root_bash" "$INSTALL_DIR/ah-tracefs-kprobe.sh"
}

enable() {
  local root_bash root_path
  root_bash="$(ah_resolve_root_tool bash)" || {
    echo "ERROR: no root-owned bash on the system PATH ($AH_ROOT_PATH_CANDIDATES)." >&2
    exit 1
  }
  root_path="$(ah_root_path)"
  # shellcheck disable=SC2034 # read as var:WRAPPER_TEXT by ah_install_root_owned_tree.
  WRAPPER_TEXT="$(render_wrapper "$root_bash" "$root_path")"
  DROP_IN_TEXT="$(render_drop_in)"

  local check
  check="$(mktemp)"
  printf '%s\n' "$DROP_IN_TEXT" >"$check"
  if ! visudo -cf "$check" >/dev/null; then
    echo "ERROR: generated sudoers fragment failed visudo validation. Contents:" >&2
    cat "$check" >&2
    rm -f "$check"
    exit 1
  fi
  rm -f "$check"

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
  ah_report_drop_in_loaded "$DROP_IN" "$KPROBE"
}

case "$ACTION" in
render) render_drop_in ;;
enable) enable ;;
disable | uninstall) ah_uninstall_root_owned "$DROP_IN" "$INSTALL_DIR" ;;
esac
