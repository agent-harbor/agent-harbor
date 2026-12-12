#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The root test daemon that scripts/start-ah-fs-snapshots-daemon.sh launches
# spawns zfs, btrfs, chown, mount and fusermount3 by bare name, so the PATH it
# is given decides what runs as root. It must be the fixed root PATH
# (ah_root_path in scripts/lib/root-owned-install.sh), never the caller's: a
# dev shell puts the checkout's tracked dev-bin/ (and node_modules/.bin) first,
# and a `zfs` planted there would run as root.
#
# Runs the real start script with --no-build --skip-mount, the caller's PATH
# starting with the checkout's dev-bin and a developer-owned directory holding
# a planted `zfs`, and stand-ins for everything privileged: a `sudo` that
# records each command instead of running it (and so never escalates), a
# daemonctl that answers the path queries and pings once the "launch" is
# recorded, and `systemd-run`/`systemctl` shims. The script takes sudo by an
# absolute, root-owned path (ah_sudo_command), so the recording sudo is
# handed to it through the test seam AH_TEST_SUDO_STUB (accepted only for an
# unprivileged run and for a stand-in this test owns inside its own temporary
# directory, AH_TEST_TMP_ROOT; see ah_test_sudo_stub_ok); a refused stand-in
# makes the script fail instead of falling back to the real sudo, and the test
# fails when the sudo check did not reach the stand-in or anything asked for a
# password. Run as root, the script is in its root mode (the one the
# agent-iteration drop-in runs, with no sudo at all and its records in a
# state directory redirected into the test's temporary directory), and the
# launch is read from the systemd-run stand-in instead. Then it checks the PATH
# handed to `systemd-run --setenv=PATH=`: absolute, root-owned directories
# only, none of them dev-bin, node_modules, the checkout or the sandbox.
# Restore `DAEMON_PATH="/run/wrappers/bin:$PATH"` and it fails.
#
# Linux only (systemd-run launch path). Nothing is mounted, launched or
# escalated.

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
LOG_FILE="$LOG_DIR/root-daemon-path-$$-$(date +%s%N).log"
mkdir -p "$LOG_DIR"
: >"$LOG_FILE"

fail() {
  echo "FAIL: $*" >>"$LOG_FILE"
  echo "FAIL: $* (log: $LOG_FILE, $(wc -c <"$LOG_FILE") bytes)" >&2
  exit 1
}

if [ "$(uname -s)" != "Linux" ]; then
  echo "skip: the systemd-run launch path is Linux-only" >>"$LOG_FILE"
  exit 0
fi

# shellcheck source=../lib/root-owned-install.sh
source "$REPO_ROOT/scripts/lib/root-owned-install.sh"

TMP_ROOT="$(mktemp -d)"
SLEEPER_PID=""
cleanup() {
  if [ -n "$SLEEPER_PID" ]; then
    kill "$SLEEPER_PID" 2>/dev/null || true
    wait "$SLEEPER_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

STUBS="$TMP_ROOT/stubs"
PLANTED="$TMP_ROOT/planted-bin"
TARGET="$TMP_ROOT/target"
RUNTIME="$TMP_ROOT/run"
RECORD="$TMP_ROOT/sudo.log"
LAUNCHED="$TMP_ROOT/launched"
mkdir -p "$STUBS" "$PLANTED" "$TARGET/release" "$RUNTIME" "$TMP_ROOT/home"

# Stands in for the daemon's main process in `systemctl show -p MainPID`.
sleep 300 &
SLEEPER_PID=$!

write_exe() {
  cat >"$1"
  chmod 0755 "$1"
}

# Records every privileged command; never runs one. A `systemd-run` launch is
# remembered so the stand-in daemonctl can answer the readiness ping.
write_exe "$STUBS/sudo" <<EOF
#!/usr/bin/env bash
printf 'sudo' >>"$RECORD"
printf ' %q' "\$@" >>"$RECORD"
printf '\n' >>"$RECORD"
for arg in "\$@"; do
  [ "\$arg" = systemd-run ] && : >"$LAUNCHED"
done
[ "\${1:-}" = tee ] || [ "\${2:-}" = tee ] && cat >/dev/null
exit 0
EOF
# Reached directly only in root mode (unprivileged, the sudo stand-in records
# the launch and runs nothing); records the same way.
write_exe "$STUBS/systemd-run" <<EOF
#!/usr/bin/env bash
printf 'systemd-run' >>"$RECORD"
printf ' %q' "\$@" >>"$RECORD"
printf '\n' >>"$RECORD"
: >"$LAUNCHED"
exit 0
EOF
write_exe "$STUBS/systemctl" <<EOF
#!/bin/sh
case "\$*" in
*MainPID*) echo $SLEEPER_PID ;;
esac
exit 0
EOF
write_exe "$PLANTED/zfs" <<'EOF'
#!/bin/sh
echo "planted zfs ran" >&2
exit 1
EOF
write_exe "$TARGET/release/ah-fs-snapshots-daemon" <<'EOF'
#!/bin/sh
exit 1
EOF
write_exe "$TARGET/release/ah-fs-snapshots-daemonctl" <<EOF
#!/bin/sh
case "\$1" in
print-socket-path) echo "$RUNTIME/agentharborfsd/root-daemon-path-test/ah-fs-snapshots-daemon" ;;
print-fuse-runtime-dir) echo "$RUNTIME/fuse" ;;
print-log-dir) echo "$TMP_ROOT/logs" ;;
print-mount-point) echo "$RUNTIME/mount" ;;
--socket-path) [ -e "$LAUNCHED" ] && [ "\$3" = ping ] ;;
*) exit 1 ;;
esac
EOF

# The caller's PATH as a dev shell builds it: the checkout's dev-bin first,
# then a developer-owned directory with a planted zfs, then the stand-ins.
CALLER_PATH="$REPO_ROOT/dev-bin:$PLANTED:$STUBS:$PATH"

# Root mode keeps its launch records in a root-owned state directory: keep it
# inside the temporary directory too (as the generated wrapper pins it).
# Unprivileged, the recording sudo goes in through the test seam (root never
# takes it, and runs no sudo at all).
if [ "$(id -u)" = "0" ]; then
  MODE_ENV=(AH_ITERATION_STATE_DIR="$(cd -P "$TMP_ROOT" && pwd -P)/state/root-daemon-path-test")
  echo "running as root: the start script's root mode is tested" >>"$LOG_FILE"
else
  MODE_ENV=(AH_TEST_TMP_ROOT="$TMP_ROOT" AH_TEST_SUDO_STUB="$STUBS/sudo")
fi

set +e
env -u SUDO_UID -u SUDO_GID -u SUDO_USER -u AH_TEST_SUDO_STUB -u AH_TEST_TMP_ROOT \
  "${MODE_ENV[@]}" \
  PATH="$CALLER_PATH" \
  HOME="$TMP_ROOT/home" \
  XDG_RUNTIME_DIR="$RUNTIME" \
  CARGO_TARGET_DIR="$TARGET" \
  AGENTHARBORFS_FUSE_HOST_BIN="$TARGET/release/agentharborfs-fuse-host" \
  AH_TEST_FUSE_UNAVAILABLE="not needed by this test" \
  timeout 120 bash "$REPO_ROOT/scripts/start-ah-fs-snapshots-daemon.sh" --no-build --skip-mount \
  >>"$LOG_FILE" 2>&1
status=$?
set -e
{
  echo "--- start script exit: $status"
  echo "--- recorded privileged commands:"
  cat "$RECORD" 2>/dev/null || true
} >>"$LOG_FILE"
if grep -qiE 'terminal is required|password is required|\[sudo\] password' "$LOG_FILE"; then
  fail "the start script reached a real sudo (it asked for a password) instead of the recording stand-in"
fi
[ "$status" -eq 0 ] || fail "start-ah-fs-snapshots-daemon.sh exited $status"
if [ "$(id -u)" != "0" ]; then
  [ "$(head -1 "$RECORD" 2>/dev/null)" = "sudo -n true" ] ||
    fail "the sudo check did not reach the recording stand-in (first recorded command: '$(head -1 "$RECORD" 2>/dev/null)')"
fi

launch="$(grep -E '^(sudo )?systemd-run ' "$RECORD" || true)"
[ -n "$launch" ] || fail "no systemd-run launch was recorded"
daemon_path="$(printf '%s\n' "$launch" | grep -oE -- '--setenv=PATH=[^ ]+' | head -1)"
daemon_path="${daemon_path#--setenv=PATH=}"
# printf %q escapes ':' nowhere and '/' nowhere; undo any backslash escapes.
daemon_path="$(printf '%b' "${daemon_path//\\/}")"
echo "--- daemon PATH: $daemon_path" >>"$LOG_FILE"
[ -n "$daemon_path" ] || fail "the launch passed no PATH"

IFS=: read -r -a entries <<<"$daemon_path"
# The caller's directories first, so a regression names the dev-bin entry.
for entry in "${entries[@]}"; do
  case "$entry" in
  /*) ;;
  *) fail "daemon PATH entry '$entry' is not absolute" ;;
  esac
  case "$entry" in
  *dev-bin* | *node_modules* | "$REPO_ROOT" | "$REPO_ROOT"/* | "$TMP_ROOT" | "$TMP_ROOT"/*)
    fail "daemon PATH contains the caller's directory '$entry'"
    ;;
  esac
done
for entry in "${entries[@]}"; do
  ah_root_owned_dir_chain_ok "$entry" || fail "daemon PATH entry '$entry' is not an existing directory only root can write"
done
if PATH="$daemon_path" command -v zfs >/dev/null 2>&1; then
  resolved="$(PATH="$daemon_path" command -v zfs)"
  [ "$resolved" != "$PLANTED/zfs" ] || fail "zfs resolves to the planted $resolved"
fi
echo "PASS" >>"$LOG_FILE"
