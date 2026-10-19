#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Regression test for ah_zfs (scripts/lib/zfs-privilege-fallback.sh), the
# unprivileged-first `zfs` wrapper used by create-test-filesystems.sh.
#
# The bug it guards against: the unprivileged attempt was a plain
# `out="$(zfs ...)"` assignment, so under the caller's `set -euo pipefail` a
# "permission denied" aborted the whole script before the sudo fallback ran.
# Each case therefore calls ah_zfs as a bare statement in a child shell with
# errexit enabled, exactly as create-test-filesystems.sh does.
#
# Why fakes: `zfs` and `sudo` are replaced with recording stubs because the
# real ones would mutate host ZFS datasets and require root, and because the
# failure modes under test (a missing delegation, the mount-only-by-root
# outcome) cannot be produced on demand on a developer host. PATH inside each
# case holds only the stubs and symlinks to the few tools the wrapper needs,
# so the real `zfs` and `sudo` are unreachable.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LIB="$REPO_ROOT/scripts/lib/zfs-privilege-fallback.sh"
LOG_DIR="$REPO_ROOT/target/test-logs"
TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/zfs-privilege-fallback.XXXXXX")"
CALL_LOG="$TMP_ROOT/calls.log"
CASE_STDERR="$TMP_ROOT/stderr.log"
TEST_PASSED=0

mkdir -p "$LOG_DIR"
LOG_FILE="$(mktemp "$LOG_DIR/zfs-privilege-fallback.XXXXXX")"
exec 3>&1 4>&2
exec >>"$LOG_FILE" 2>&1

finish() {
  local status=$?
  local size

  rm -rf "$TMP_ROOT"
  if [ "$status" -ne 0 ] && [ "$TEST_PASSED" -ne 1 ]; then
    size="$(wc -c <"$LOG_FILE" | tr -d ' ')"
    printf 'ZFS privilege fallback test log: %s (%s bytes)\n' \
      "$LOG_FILE" "$size" >&4
  fi
}
trap finish EXIT

fail() {
  printf 'FAIL: %s\n' "$1"
  exit 1
}

# Isolated PATH: stubs in their own directories so a case can drop sudo, plus
# the real tools the wrapper and the stubs use.
ZFS_BIN="$TMP_ROOT/zfs-bin"
SUDO_BIN="$TMP_ROOT/sudo-bin"
TOOLS_BIN="$TMP_ROOT/tools-bin"
mkdir -p "$ZFS_BIN" "$SUDO_BIN" "$TOOLS_BIN"
for tool in bash grep; do
  tool_path="$(command -v "$tool")" || fail "required tool '$tool' not found"
  ln -s "$tool_path" "$TOOLS_BIN/$tool"
done
BASH_BIN="$TOOLS_BIN/bash"

# Fake zfs. AH_FAKE_ZFS_MODE selects the outcome; messages match OpenZFS's.
cat >"$ZFS_BIN/zfs" <<'EOF'
#!/usr/bin/env bash
printf 'zfs' >>"$AH_FAKE_CALL_LOG"
printf ' %s' "$@" >>"$AH_FAKE_CALL_LOG"
printf '\n' >>"$AH_FAKE_CALL_LOG"
case "$AH_FAKE_ZFS_MODE" in
ok)
  exit 0
  ;;
denied)
  printf "cannot create 'zfs_root/AH_test_zfs': permission denied\n" >&2
  exit 1
  ;;
mount-root)
  printf 'filesystem successfully created, but it may only be mounted by root\n' >&2
  exit 1
  ;;
*)
  printf 'fake zfs: unknown mode %s\n' "$AH_FAKE_ZFS_MODE" >&2
  exit 99
  ;;
esac
EOF

# Fake sudo. Records the escalated command and exits with AH_FAKE_SUDO_STATUS.
cat >"$SUDO_BIN/sudo" <<'EOF'
#!/usr/bin/env bash
printf 'sudo' >>"$AH_FAKE_CALL_LOG"
printf ' %s' "$@" >>"$AH_FAKE_CALL_LOG"
printf '\n' >>"$AH_FAKE_CALL_LOG"
if [ "$AH_FAKE_SUDO_STATUS" -ne 0 ]; then
  printf 'fake sudo: zfs failed\n' >&2
fi
exit "$AH_FAKE_SUDO_STATUS"
EOF
chmod +x "$ZFS_BIN/zfs" "$SUDO_BIN/sudo"

# Child-shell driver: same shell options as create-test-filesystems.sh and a
# bare ah_zfs statement, so errexit is active inside the function. Its exit
# status is ah_zfs's return value (or the status errexit aborted with).
DRIVER="$TMP_ROOT/driver.sh"
cat >"$DRIVER" <<'EOF'
set -euo pipefail
# shellcheck source=/dev/null
source "$AH_ZFS_LIB"
ah_zfs "$@"
printf 'ah_zfs returned normally\n'
EOF

CASE_STATUS=0
CASE_STDOUT=""

# run_case <zfs-mode> <sudo-status|absent> <zfs args...>
run_case() {
  local zfs_mode="$1"
  local sudo_status="$2"
  local case_path="$ZFS_BIN:$SUDO_BIN:$TOOLS_BIN"
  shift 2

  if [ "$sudo_status" = "absent" ]; then
    case_path="$ZFS_BIN:$TOOLS_BIN"
    sudo_status=0
  fi
  : >"$CALL_LOG"
  : >"$CASE_STDERR"
  CASE_STATUS=0
  CASE_STDOUT="$(
    env -i PATH="$case_path" \
      AH_ZFS_LIB="$LIB" \
      AH_FAKE_CALL_LOG="$CALL_LOG" \
      AH_FAKE_ZFS_MODE="$zfs_mode" \
      AH_FAKE_SUDO_STATUS="$sudo_status" \
      "$BASH_BIN" "$DRIVER" "$@" 2>"$CASE_STDERR"
  )" || CASE_STATUS=$?
  printf 'status=%s\nstdout:\n%s\nstderr:\n' "$CASE_STATUS" "$CASE_STDOUT"
  cat "$CASE_STDERR"
  printf 'calls:\n'
  cat "$CALL_LOG"
}

assert_status() {
  local name="$1"
  local expected="$2"
  [ "$CASE_STATUS" -eq "$expected" ] ||
    fail "$name: ah_zfs exited $CASE_STATUS, expected $expected"
}

assert_calls() {
  local name="$1"
  local expected="$2"
  local actual
  actual="$(cat "$CALL_LOG")"
  [ "$actual" = "$expected" ] ||
    fail "$name: unexpected commands; expected '$expected', got '$actual'"
}

assert_stderr_contains() {
  local name="$1"
  local needle="$2"
  grep -qF -- "$needle" "$CASE_STDERR" ||
    fail "$name: stderr lacks '$needle'"
}

ARGS=(create -o canmount=noauto zfs_root/AH_test_zfs)
ZFS_CALL="zfs create -o canmount=noauto zfs_root/AH_test_zfs"
SUDO_CALL="sudo zfs create -o canmount=noauto zfs_root/AH_test_zfs"

printf '\nCASE: delegated zfs succeeds\n'
run_case ok 0 "${ARGS[@]}"
assert_status "delegated success" 0
assert_calls "delegated success" "$ZFS_CALL"

printf '\nCASE: permission denied, sudo zfs succeeds\n'
run_case denied 0 "${ARGS[@]}"
assert_status "sudo fallback" 0
assert_calls "sudo fallback" "$ZFS_CALL"$'\n'"$SUDO_CALL"
[ "$CASE_STDOUT" = "ah_zfs returned normally" ] ||
  fail "sudo fallback: caller did not continue after ah_zfs"

printf '\nCASE: created but may only be mounted by root\n'
run_case mount-root 0 "${ARGS[@]}"
assert_status "mount-only-by-root" 0
assert_calls "mount-only-by-root" "$ZFS_CALL"
[ "$CASE_STDOUT" = "ah_zfs returned normally" ] ||
  fail "mount-only-by-root: caller did not continue after ah_zfs"

# Both attempts fail: ah_zfs must reach sudo and hand back sudo's status (37),
# not be killed by errexit at the unprivileged attempt with zfs's status (1).
printf '\nCASE: permission denied, sudo zfs fails\n'
run_case denied 37 "${ARGS[@]}"
assert_status "both fail" 37
assert_calls "both fail" "$ZFS_CALL"$'\n'"$SUDO_CALL"
[ -z "$CASE_STDOUT" ] ||
  fail "both fail: caller continued after a failed ah_zfs"

# No sudo (e.g. a container holding a zoned dataset): the unprivileged
# diagnostic must be shown and its status returned.
printf '\nCASE: permission denied, no sudo available\n'
run_case denied absent "${ARGS[@]}"
assert_status "no sudo" 1
assert_calls "no sudo" "$ZFS_CALL"
assert_stderr_contains "no sudo" "permission denied"

# The cases above exercise the library. Guard the wiring too: the script must
# take ah_zfs from that library rather than carry its own copy, or a re-inlined
# definition could reintroduce the errexit bug without failing this test.
printf '\nCASE: create-test-filesystems.sh uses the library\n'
CREATE_SCRIPT="$REPO_ROOT/scripts/create-test-filesystems.sh"
grep -qxF 'source "$SCRIPT_DIR/lib/zfs-privilege-fallback.sh"' "$CREATE_SCRIPT" ||
  fail "create-test-filesystems.sh does not source lib/zfs-privilege-fallback.sh"
if grep -qE '^[[:space:]]*(function[[:space:]]+)?ah_zfs[[:space:]]*\(\)' "$CREATE_SCRIPT"; then
  fail "create-test-filesystems.sh defines its own ah_zfs"
fi

TEST_PASSED=1
printf 'ZFS privilege fallback test passed\n' >&3
