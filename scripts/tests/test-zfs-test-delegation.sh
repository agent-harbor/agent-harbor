#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/zfs-test-delegation.XXXXXX")"
CASE_LOG="$TMP_ROOT/case.log"
ALLOW_OUTPUT="$TMP_ROOT/zfs-allow.txt"
TEST_PASSED=0

mkdir -p "$LOG_DIR" "$TMP_ROOT/bin"
LOG_FILE="$(mktemp "$LOG_DIR/zfs-test-delegation.XXXXXX")"
exec 3>&1 4>&2
exec >>"$LOG_FILE" 2>&1

finish() {
  local status=$?
  local size

  rm -rf "$TMP_ROOT"
  if [ "$status" -ne 0 ] && [ "$TEST_PASSED" -ne 1 ]; then
    size="$(wc -c <"$LOG_FILE" | tr -d ' ')"
    printf 'ZFS delegation test log: %s (%s bytes)\n' \
      "$LOG_FILE" "$size" >&4
  fi
}
trap finish EXIT

fail() {
  printf 'FAIL: %s\n' "$1"
  exit 1
}

cat >"$TMP_ROOT/bin/zfs" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

printf 'zfs' >>"$AH_ZFS_CASE_LOG"
printf '\t%s' "$@" >>"$AH_ZFS_CASE_LOG"
printf '\n' >>"$AH_ZFS_CASE_LOG"
printf 'zfs' >>"$AH_ZFS_TEST_LOG"
printf '\t%s' "$@" >>"$AH_ZFS_TEST_LOG"
printf '\n' >>"$AH_ZFS_TEST_LOG"

  if [ "$#" -eq 2 ] && [ "$1" = "allow" ] &&
    [ "$2" = "$AH_ZFS_TEST_DATASET" ]; then
    if [ -n "${AH_ZFS_ALLOW_QUERY_FAILURE:-}" ]; then
      printf '%s\n' "${AH_ZFS_ALLOW_QUERY_DIAGNOSTIC:-}" >&2
      exit "$AH_ZFS_ALLOW_QUERY_FAILURE"
  fi
  cat "$AH_ZFS_ALLOW_OUTPUT"
  exit 0
fi

if [ "${AH_ZFS_EMULATE_DATASET:-}" = "1" ]; then
  if [ "$#" -eq 2 ] && [ "$1" = "list" ] &&
    [ "$2" = "$AH_ZFS_TEST_DATASET" ]; then
    exit 0
  fi
  if [ "$#" -eq 6 ] && [ "$1" = "get" ] && [ "$2" = "-H" ] &&
    [ "$3" = "-o" ] && [ "$4" = "value" ]; then
    case "$5" in
    mountpoint)
      printf '%s\n' "$AH_ZFS_TEST_MOUNTPOINT"
      ;;
    mounted)
      if [ -n "${AH_ZFS_MOUNTED_QUERY_FAILURE:-}" ]; then
        exit "$AH_ZFS_MOUNTED_QUERY_FAILURE"
      fi
      printf '%s\n' "${AH_ZFS_MOUNTED_STATE:-yes}"
      ;;
    used | available | referenced)
      printf '1M\n'
      ;;
    quota)
      printf 'none\n'
      ;;
    *) exit 1 ;;
    esac
    exit 0
  fi
fi

exit 1
EOF

cat >"$TMP_ROOT/bin/sudo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

printf 'sudo' >>"$AH_ZFS_CASE_LOG"
printf '\t%s' "$@" >>"$AH_ZFS_CASE_LOG"
printf '\n' >>"$AH_ZFS_CASE_LOG"
printf 'sudo' >>"$AH_ZFS_TEST_LOG"
printf '\t%s' "$@" >>"$AH_ZFS_TEST_LOG"
printf '\n' >>"$AH_ZFS_TEST_LOG"

if [ "${AH_ZFS_SUDO_FAILURE:-}" = "allow" ] &&
  [ "${1:-}" = "zfs" ] && [ "${2:-}" = "allow" ]; then
  exit 41
fi
if [ "${AH_ZFS_SUDO_FAILURE:-}" = "chown" ] &&
  [ "${1:-}" = "chown" ]; then
  exit 42
fi
EOF
chmod +x "$TMP_ROOT/bin/zfs" "$TMP_ROOT/bin/sudo"

export PATH="$TMP_ROOT/bin:$PATH"
export AH_ZFS_CASE_LOG="$CASE_LOG"
export AH_ZFS_TEST_LOG="$LOG_FILE"
export AH_ZFS_ALLOW_OUTPUT="$ALLOW_OUTPUT"
export AH_ZFS_TEST_DATASET="tank/agent-harbor/test_dataset"

# shellcheck source=../lib/zfs-test-delegation.sh
source "$REPO_ROOT/scripts/lib/zfs-test-delegation.sh"

TEST_USER="test.user"
TEST_GID="4242"
TEST_MOUNTPOINT="/tank/agent-harbor/test_dataset"
TEST_ANCESTOR="tank/agent-harbor"
EXPECTED_DELEGATIONS="snapshot,clone,create,destroy,mount,mountpoint,userprop"
COMPLETE_ALLOW_OUTPUT="userprop,mountpoint,mount,destroy,create,clone,snapshot,extra"
EXPECTED_ALLOW_QUERY=$(
  printf 'zfs\tallow\t%s' "$AH_ZFS_TEST_DATASET"
)
EXPECTED_ALLOW_REPAIR=$(
  printf 'sudo\tzfs\tallow\t-u\t%s\t%s\t%s' \
    "$TEST_USER" "$EXPECTED_DELEGATIONS" "$AH_ZFS_TEST_DATASET"
)
EXPECTED_CHOWN_REPAIR=$(
  printf 'sudo\tchown\t-R\t%s:%s\t%s' \
    "$TEST_USER" "$TEST_GID" "$TEST_MOUNTPOINT"
)

begin_case() {
  local name="$1"

  printf '\nCASE: %s\n' "$name"
  : >"$CASE_LOG"
  unset AH_ZFS_ALLOW_QUERY_DIAGNOSTIC AH_ZFS_ALLOW_QUERY_FAILURE \
    AH_ZFS_MOUNTED_QUERY_FAILURE AH_ZFS_MOUNTED_STATE AH_ZFS_SUDO_FAILURE
}

append_allow_block() {
  local dataset="$1"
  local section="$2"
  local user="$3"
  local permissions="$4"

  cat >>"$ALLOW_OUTPUT" <<EOF
---- Permissions on $dataset --------------------------------
$section:
        user $user $permissions
EOF
}

run_case() {
  local name="$1"
  local dataset_was_created="${2:-0}"

  begin_case "$name"
  ah_ensure_zfs_test_dataset_access \
    "$TEST_USER" "$TEST_GID" "$AH_ZFS_TEST_DATASET" "$TEST_MOUNTPOINT" \
    "$dataset_was_created"
  printf '%s commands:\n' "$name"
  cat "$CASE_LOG"
}

assert_command_log() {
  local name="$1"
  local expected="$2"
  local actual

  actual="$(cat "$CASE_LOG")"
  [ "$actual" = "$expected" ] ||
    fail "$name invoked unexpected commands"
}

assert_exact_repair() {
  local name="$1"
  local expected

  expected=$(
    printf '%s\n%s\n%s' \
      "$EXPECTED_ALLOW_QUERY" "$EXPECTED_ALLOW_REPAIR" "$EXPECTED_CHOWN_REPAIR"
  )
  assert_command_log "$name" "$expected"
}

assert_contains() {
  local name="$1"
  local haystack="$2"
  local needle="$3"

  [[ "$haystack" == *"$needle"* ]] ||
    fail "$name did not contain: $needle"
}

assert_not_contains() {
  local name="$1"
  local haystack="$2"
  local needle="$3"

  [[ "$haystack" != *"$needle"* ]] ||
    fail "$name unexpectedly contained: $needle"
}

delegations_without() {
  local omitted="$1"
  local delegation
  local IFS=,
  local -a remaining=()

  for delegation in "${AH_ZFS_TEST_REQUIRED_DELEGATIONS[@]}"; do
    if [ "$delegation" != "$omitted" ]; then
      remaining+=("$delegation")
    fi
  done
  printf '%s\n' "${remaining[*]}"
}

# A complete local grant uses the real documented OpenZFS block and section
# format. Extra permissions are harmless and must not trigger a repair.
: >"$ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
  "$TEST_USER" "$COMPLETE_ALLOW_OUTPUT"
run_case "complete delegation"
assert_command_log "complete delegation" "$EXPECTED_ALLOW_QUERY"

# OpenZFS reports inherited grants in the ancestor dataset block. A
# Local+Descendent grant there is effective on the target and must not be
# repaired.
: >"$ALLOW_OUTPUT"
append_allow_block \
  "$TEST_ANCESTOR" "Local+Descendent permissions" \
  "$TEST_USER" "$COMPLETE_ALLOW_OUTPUT"
run_case "inherited complete delegation"
assert_command_log "inherited complete delegation" "$EXPECTED_ALLOW_QUERY"

# Applicable permissions can be composed across target-local and inherited
# descendent grants. The parser must union exact permission tokens from every
# applicable block without accepting either incomplete block alone.
: >"$ALLOW_OUTPUT"
append_allow_block \
  "$TEST_ANCESTOR" "Descendent permissions" \
  "$TEST_USER" "snapshot,clone,create"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local permissions" \
  "$TEST_USER" "destroy,mount,mountpoint,userprop"
run_case "split inherited and local delegation"
assert_command_log "split inherited and local delegation" "$EXPECTED_ALLOW_QUERY"

# Creation still needs an ownership repair even when delegation is already
# complete through an ancestor.
: >"$ALLOW_OUTPUT"
append_allow_block \
  "$TEST_ANCESTOR" "Descendent permissions" \
  "$TEST_USER" "$COMPLETE_ALLOW_OUTPUT"
run_case "new dataset with inherited complete delegation" 1
assert_command_log \
  "new dataset with inherited complete delegation" \
  "$(printf '%s\n%s' "$EXPECTED_ALLOW_QUERY" "$EXPECTED_CHOWN_REPAIR")"

: >"$ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
  "$TEST_USER" "$(delegations_without userprop),userpropextra"
run_case "missing userprop"
assert_exact_repair "missing userprop"

: >"$ALLOW_OUTPUT"
run_case "empty delegation"
assert_exact_repair "empty delegation"

for delegation in snapshot clone create destroy mount mountpoint; do
  : >"$ALLOW_OUTPUT"
  append_allow_block \
    "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
    "$TEST_USER" "$(delegations_without "$delegation"),${delegation}extra"
  run_case "missing $delegation"
  assert_exact_repair "missing $delegation"
done

# Exact comparisons must reject similarly named users, local-only grants on an
# ancestor, descendent-only grants on the target, and unrelated dataset
# prefixes.
: >"$ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
  "testXuser" "$COMPLETE_ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
  "$TEST_USER-extra" "$COMPLETE_ALLOW_OUTPUT"
append_allow_block \
  "$TEST_ANCESTOR" "Local permissions" \
  "$TEST_USER" "$COMPLETE_ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Descendent permissions" \
  "$TEST_USER" "$COMPLETE_ALLOW_OUTPUT"
append_allow_block \
  "$TEST_ANCESTOR-other" "Local+Descendent permissions" \
  "$TEST_USER" "$COMPLETE_ALLOW_OUTPUT"
run_case "non-applicable and similarly named grants"
assert_exact_repair "non-applicable and similarly named grants"

# A failed or malformed read is not proof that delegation is incomplete. It
# must propagate without attempting privileged repair.
begin_case "failed permission inspection"
: >"$ALLOW_OUTPUT"
export AH_ZFS_ALLOW_QUERY_FAILURE=1
export AH_ZFS_ALLOW_QUERY_DIAGNOSTIC="permission denied by fixture"
if ah_ensure_zfs_test_dataset_access \
  "$TEST_USER" "$TEST_GID" "$AH_ZFS_TEST_DATASET" "$TEST_MOUNTPOINT" 0; then
  fail "failed permission inspection was reported as success"
else
  command_status=$?
fi
[ "$command_status" -eq 2 ] ||
  fail "failed permission inspection returned $command_status instead of 2"
assert_command_log "failed permission inspection" "$EXPECTED_ALLOW_QUERY"

begin_case "failed strict permission inspection preserves diagnostic"
export AH_ZFS_ALLOW_QUERY_FAILURE=19
export AH_ZFS_ALLOW_QUERY_DIAGNOSTIC="permission denied by fixture"
if strict_output="$(ah_require_zfs_test_delegation \
  "$TEST_USER" "$AH_ZFS_TEST_DATASET" 2>&1)"; then
  fail "failed strict permission inspection was reported as success"
else
  command_status=$?
fi
[ "$command_status" -eq 2 ] ||
  fail "failed strict permission inspection returned $command_status instead of 2"
assert_contains \
  "failed strict permission inspection preserves diagnostic" "$strict_output" \
  "zfs allow diagnostic: permission denied by fixture"
assert_not_contains \
  "failed strict permission inspection preserves diagnostic" "$strict_output" \
  "Missing delegated permissions:"

begin_case "malformed permission inspection"
printf 'unexpected output\n' >"$ALLOW_OUTPUT"
if ah_ensure_zfs_test_dataset_access \
  "$TEST_USER" "$TEST_GID" "$AH_ZFS_TEST_DATASET" "$TEST_MOUNTPOINT" 0; then
  fail "malformed permission inspection was reported as success"
else
  command_status=$?
fi
[ "$command_status" -eq 2 ] ||
  fail "malformed permission inspection returned $command_status instead of 2"
assert_command_log "malformed permission inspection" "$EXPECTED_ALLOW_QUERY"

begin_case "malformed permission inspection after dataset header"
cat >"$ALLOW_OUTPUT" <<EOF
---- Permissions on $AH_ZFS_TEST_DATASET --------------------------------
Unexpected permissions heading:
        user $TEST_USER $COMPLETE_ALLOW_OUTPUT
EOF
if ah_ensure_zfs_test_dataset_access \
  "$TEST_USER" "$TEST_GID" "$AH_ZFS_TEST_DATASET" "$TEST_MOUNTPOINT" 0; then
  fail "malformed in-block permission inspection was reported as success"
else
  command_status=$?
fi
[ "$command_status" -eq 2 ] ||
  fail "malformed in-block inspection returned $command_status instead of 2"
assert_command_log \
  "malformed permission inspection after dataset header" "$EXPECTED_ALLOW_QUERY"

# Repair and ownership failures must stop the helper and retain the command
# status. In particular, failed delegation must not proceed to chown.
: >"$ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
  "$TEST_USER" "$(delegations_without userprop)"
begin_case "failed delegation repair"
export AH_ZFS_SUDO_FAILURE=allow
if ah_ensure_zfs_test_dataset_access \
  "$TEST_USER" "$TEST_GID" "$AH_ZFS_TEST_DATASET" "$TEST_MOUNTPOINT" 0; then
  fail "failed delegation repair was reported as success"
else
  command_status=$?
fi
[ "$command_status" -eq 41 ] ||
  fail "failed delegation repair returned $command_status instead of 41"
assert_command_log \
  "failed delegation repair" \
  "$(printf '%s\n%s' "$EXPECTED_ALLOW_QUERY" "$EXPECTED_ALLOW_REPAIR")"

begin_case "failed ownership repair"
export AH_ZFS_SUDO_FAILURE=chown
if ah_ensure_zfs_test_dataset_access \
  "$TEST_USER" "$TEST_GID" "$AH_ZFS_TEST_DATASET" "$TEST_MOUNTPOINT" 0; then
  fail "failed ownership repair was reported as success"
else
  command_status=$?
fi
[ "$command_status" -eq 42 ] ||
  fail "failed ownership repair returned $command_status instead of 42"
assert_exact_repair "failed ownership repair"

begin_case "invalid creation state"
: >"$ALLOW_OUTPUT"
if ah_ensure_zfs_test_dataset_access \
  "$TEST_USER" "$TEST_GID" "$AH_ZFS_TEST_DATASET" "$TEST_MOUNTPOINT" invalid; then
  fail "invalid creation state was reported as success"
else
  command_status=$?
fi
[ "$command_status" -eq 2 ] ||
  fail "invalid creation state returned $command_status instead of 2"
assert_command_log "invalid creation state" ""

# The strict checker must expose the exact incomplete state and remediation,
# both as a sourced helper and through the standalone interface consumed by
# Rust integration tests.
: >"$ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
  "$TEST_USER" "$(delegations_without clone | sed 's/,userprop//')"
begin_case "strict incomplete delegation"
if strict_output="$(ah_require_zfs_test_delegation \
  "$TEST_USER" "$AH_ZFS_TEST_DATASET" 2>&1)"; then
  fail "strict checker reported incomplete delegation as ready"
else
  command_status=$?
fi
[ "$command_status" -eq 1 ] ||
  fail "strict checker returned $command_status instead of 1"
assert_contains \
  "strict incomplete delegation" "$strict_output" \
  "ZFS delegation for '$AH_ZFS_TEST_DATASET' is incomplete for user '$TEST_USER'."
assert_contains \
  "strict incomplete delegation" "$strict_output" \
  "Missing delegated permissions: clone,userprop"
assert_contains \
  "strict incomplete delegation" "$strict_output" \
  "Run 'just create-test-filesystems' to repair the ZFS test environment."

begin_case "standalone strict incomplete delegation"
if strict_output="$(bash "$REPO_ROOT/scripts/check-zfs-test-delegation.sh" \
  "$AH_ZFS_TEST_DATASET" "$TEST_USER" 2>&1)"; then
  fail "standalone checker reported incomplete delegation as ready"
else
  command_status=$?
fi
[ "$command_status" -eq 1 ] ||
  fail "standalone checker returned $command_status instead of 1"
assert_contains \
  "standalone strict incomplete delegation" "$strict_output" \
  "Missing delegated permissions: clone,userprop"

begin_case "strict inconclusive delegation"
export AH_ZFS_ALLOW_QUERY_FAILURE=19
if strict_output="$(ah_require_zfs_test_delegation \
  "$TEST_USER" "$AH_ZFS_TEST_DATASET" 2>&1)"; then
  fail "strict checker reported inconclusive delegation as ready"
else
  command_status=$?
fi
[ "$command_status" -eq 2 ] ||
  fail "strict checker returned $command_status instead of 2"
assert_contains \
  "strict inconclusive delegation" "$strict_output" \
  "could not be verified"
assert_not_contains \
  "strict inconclusive delegation" "$strict_output" \
  "Missing delegated permissions:"

begin_case "strict malformed delegation"
printf 'unexpected output\n' >"$ALLOW_OUTPUT"
if strict_output="$(ah_require_zfs_test_delegation \
  "$TEST_USER" "$AH_ZFS_TEST_DATASET" 2>&1)"; then
  fail "strict checker reported malformed delegation as ready"
else
  command_status=$?
fi
[ "$command_status" -eq 2 ] ||
  fail "strict malformed checker returned $command_status instead of 2"
assert_contains \
  "strict malformed delegation" "$strict_output" \
  "could not be verified"
assert_not_contains \
  "strict malformed delegation" "$strict_output" \
  "Missing delegated permissions:"

# Exercise the developer-facing status command in a fully controlled fake ZFS
# environment. Underdelegation must make ZFS unready and the complete grant
# must make it ready; unrelated host filesystem state cannot satisfy these
# assertions because HOME and the native dataset are isolated here.
export HOME="$TMP_ROOT/home"
export AH_ZFS_NATIVE_PARENT="tank"
export AH_ZFS_TEST_DATASET="tank/AH_test_zfs/test_dataset"
export AH_ZFS_TEST_MOUNTPOINT="$TMP_ROOT/zfs-mount"
export AH_ZFS_EMULATE_DATASET=1
mkdir -p "$HOME/.cache/agent-harbor" "$AH_ZFS_TEST_MOUNTPOINT"

: >"$ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
  "$(id -un)" "$(delegations_without clone | sed 's/,userprop//')"
begin_case "filesystem status rejects incomplete delegation"
if check_output="$(bash "$REPO_ROOT/scripts/check-test-filesystems.sh" 2>&1)"; then
  fail "filesystem status reported an underdelegated-only environment as ready"
else
  command_status=$?
fi
[ "$command_status" -eq 1 ] ||
  fail "filesystem status returned $command_status instead of 1"
assert_contains \
  "filesystem status rejects incomplete delegation" "$check_output" \
  "Missing delegated permissions: clone,userprop"
assert_contains \
  "filesystem status rejects incomplete delegation" "$check_output" \
  "Run 'just create-test-filesystems' to repair the ZFS test environment."
assert_contains \
  "filesystem status rejects incomplete delegation" "$check_output" \
  "❌ ZFS test filesystem not ready"
assert_not_contains \
  "filesystem status rejects incomplete delegation" "$check_output" \
  "✅ ZFS test filesystem ready"

: >"$ALLOW_OUTPUT"
append_allow_block \
  "$AH_ZFS_TEST_DATASET" "Local+Descendent permissions" \
  "$(id -un)" "$COMPLETE_ALLOW_OUTPUT"
begin_case "filesystem status accepts complete delegation"
if check_output="$(bash "$REPO_ROOT/scripts/check-test-filesystems.sh" 2>&1)"; then
  command_status=0
else
  command_status=$?
fi
[ "$command_status" -eq 0 ] ||
  fail "filesystem status returned $command_status for complete delegation"
assert_contains \
  "filesystem status accepts complete delegation" "$check_output" \
  "✅ ZFS test filesystem ready"

begin_case "filesystem status rejects unmounted dataset"
export AH_ZFS_MOUNTED_STATE=no
if check_output="$(bash "$REPO_ROOT/scripts/check-test-filesystems.sh" 2>&1)"; then
  fail "filesystem status reported an unmounted dataset as ready"
else
  command_status=$?
fi
[ "$command_status" -eq 1 ] ||
  fail "filesystem status returned $command_status instead of 1 for unmounted dataset"
assert_contains \
  "filesystem status rejects unmounted dataset" "$check_output" \
  "Dataset not mounted"
assert_not_contains \
  "filesystem status rejects unmounted dataset" "$check_output" \
  "✅ ZFS test filesystem ready"

begin_case "filesystem status rejects inconclusive mounted inspection"
export AH_ZFS_MOUNTED_QUERY_FAILURE=23
if check_output="$(bash "$REPO_ROOT/scripts/check-test-filesystems.sh" 2>&1)"; then
  fail "filesystem status reported a failed mounted inspection as ready"
else
  command_status=$?
fi
[ "$command_status" -ne 0 ] ||
  fail "filesystem status returned success for failed mounted inspection"
assert_not_contains \
  "filesystem status rejects inconclusive mounted inspection" "$check_output" \
  "✅ ZFS test filesystem ready"
assert_contains \
  "filesystem status rejects inconclusive mounted inspection" "$check_output" \
  "Failed to inspect whether the dataset is mounted"

TEST_PASSED=1
printf 'ZFS test delegation test passed\n' >&3
