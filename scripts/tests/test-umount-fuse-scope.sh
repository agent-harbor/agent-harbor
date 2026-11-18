#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# `scripts/umount-fuse.sh <mountpoint>` may stop only the FUSE host serving
# <mountpoint>. It used to `pkill -f agentharborfs-fuse-host`, which killed
# every AgentHarborFS FUSE host on the machine — other test runs', other
# checkouts', other agents' — whenever one test unmounted its own mount.
#
# Two stand-in hosts run side by side: copies of `tail` named
# `agentharborfs-fuse-host` (the name is what a by-name kill matches), each
# taking a mount point as its last argument exactly like the real host. A fake
# `fusermount` that always fails drives umount-fuse.sh into its kill path.
# Ours must be gone afterwards; the bystander must still be running. Restore
# the old `pkill -f agentharborfs-fuse-host` and the bystander dies.
#
# Linux only (the kill path reads /proc). No real FUSE host is touched: the
# stand-ins' mount points are unique temp directories nothing else serves.

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
LOG_FILE="$LOG_DIR/umount-fuse-scope-$$-$(date +%s%N).log"
mkdir -p "$LOG_DIR"
: >"$LOG_FILE"

if [ "$(uname -s)" != "Linux" ]; then
  echo "skip: umount-fuse.sh's kill path is Linux-only (/proc)" >>"$LOG_FILE"
  exit 0
fi

TMP_ROOT="$(mktemp -d)"
OURS_PID=""
BYSTANDER_PID=""
cleanup() {
  # Only the stand-ins this test started, by PID.
  for pid in "$OURS_PID" "$BYSTANDER_PID"; do
    if [ -n "$pid" ]; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

# A killed child stays a zombie until reaped, and `kill -0` succeeds on a
# zombie, so judge "running" by the process state (proc_pid_stat(5) field 3).
is_running() {
  local stat
  stat="$(cat "/proc/$1/stat" 2>/dev/null)" || return 1
  stat="${stat##*) }"
  [ "${stat%% *}" != "Z" ]
}

fail() {
  local message="$1"
  echo "FAIL: $message" >>"$LOG_FILE"
  local size
  size="$(wc -c <"$LOG_FILE" | tr -d ' ')"
  echo "umount-fuse scope test failed; log: $LOG_FILE ($size bytes)" >&2
  exit 1
}

mkdir -p "$TMP_ROOT/bin" "$TMP_ROOT/host" "$TMP_ROOT/mnt-ours" "$TMP_ROOT/mnt-bystander"
cp "$(command -v tail)" "$TMP_ROOT/host/agentharborfs-fuse-host"
cat >"$TMP_ROOT/bin/fusermount" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
chmod +x "$TMP_ROOT/bin/fusermount"

# `tail -f /dev/null <mountpoint>` runs until killed; the mount point (a
# directory tail cannot follow) is just its last argument, like the host's.
"$TMP_ROOT/host/agentharborfs-fuse-host" -f /dev/null "$TMP_ROOT/mnt-ours" >/dev/null 2>&1 &
OURS_PID=$!
"$TMP_ROOT/host/agentharborfs-fuse-host" -f /dev/null "$TMP_ROOT/mnt-bystander" >/dev/null 2>&1 &
BYSTANDER_PID=$!
echo "ours=$OURS_PID bystander=$BYSTANDER_PID" >>"$LOG_FILE"
sleep 0.5
is_running "$OURS_PID" || fail "stand-in host for our mount did not start"
is_running "$BYSTANDER_PID" || fail "bystander stand-in host did not start"

PATH="$TMP_ROOT/bin:$PATH" "$REPO_ROOT/scripts/umount-fuse.sh" "$TMP_ROOT/mnt-ours" \
  >>"$LOG_FILE" 2>&1 || fail "umount-fuse.sh exited non-zero"

for _ in $(seq 1 50); do
  is_running "$OURS_PID" || break
  sleep 0.1
done
if is_running "$OURS_PID"; then
  fail "umount-fuse.sh did not stop the host serving the mount point it was given"
fi
if ! is_running "$BYSTANDER_PID"; then
  fail "umount-fuse.sh also killed a host serving a DIFFERENT mount point"
fi
echo "ok" >>"$LOG_FILE"
