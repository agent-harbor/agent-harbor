#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TMP_ROOT="$(mktemp -d)"
LOG_DIR="$REPO_ROOT/target/test-logs"
AH_FAKE_ZFS_LOG="$LOG_DIR/zfs-cleanup-scope-$$.log"
mkdir -p "$LOG_DIR" "$TMP_ROOT/bin"
: >"$AH_FAKE_ZFS_LOG"
trap 'rm -rf "$TMP_ROOT"' EXIT

fail() {
  local message="$1"
  local size
  size="$(wc -c <"$AH_FAKE_ZFS_LOG" | tr -d ' ')"
  echo "FAIL: $message" >&2
  echo "ZFS cleanup test log: $AH_FAKE_ZFS_LOG ($size bytes)" >&2
  exit 1
}

export AH_FAKE_ZFS_LOG
export AH_FAKE_ZFS_PARENT="rpool/AH_test_zfs/test_dataset"
export AH_FAKE_ZFS_SP_ROOT="$AH_FAKE_ZFS_PARENT/sp_zfs_build_42_100_0"
export AH_FAKE_ZFS_SP_CLONE="$AH_FAKE_ZFS_SP_ROOT-ah_clone_workspace"
export AH_FAKE_ZFS_SP_WRONG_CLONE="$AH_FAKE_ZFS_SP_ROOT-ah_clone_wrong_origin"
export AH_FAKE_ZFS_SANDBOX_ROOT="$AH_FAKE_ZFS_PARENT/ah_sandbox_test_42_100_0"
export AH_FAKE_ZFS_SANDBOX_CLONE="${AH_FAKE_ZFS_SANDBOX_ROOT}_clone"
export AH_FAKE_ZFS_LEGACY_CLONE="$AH_FAKE_ZFS_PARENT-ah_clone_ah_42"
export AH_FAKE_ZFS_LEGACY_SNAPSHOT="$AH_FAKE_ZFS_PARENT@ah_snapshot_ah_42"
export AH_FAKE_ZFS_LEGACY_WRONG_CLONE="$AH_FAKE_ZFS_PARENT-ah_clone_ah_wrong"
export AH_FAKE_ZFS_LEGACY_WRONG_SNAPSHOT="$AH_FAKE_ZFS_PARENT@ah_snapshot_ah_wrong"
export AH_FAKE_ZFS_UNRELATED="$AH_FAKE_ZFS_PARENT/unrelated"
export AH_FAKE_ZFS_FAILURE_ROOT="$AH_FAKE_ZFS_PARENT/sp_zfs_failure_42_100_0"
export AH_FAKE_ZFS_FAILURE_CLONE="$AH_FAKE_ZFS_FAILURE_ROOT-ah_clone_workspace"

cat >"$TMP_ROOT/bin/zfs" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'zfs' >>"$AH_FAKE_ZFS_LOG"
printf '\t%s' "$@" >>"$AH_FAKE_ZFS_LOG"
printf '\n' >>"$AH_FAKE_ZFS_LOG"

if [ "$1" = "list" ] && [ "$*" = "list -H -o name $AH_FAKE_ZFS_PARENT" ]; then
  printf '%s\n' "$AH_FAKE_ZFS_PARENT"
elif [ "$1" = "list" ] && [ "$*" = "list -H -t snapshot -o name" ]; then
  printf '%s\n%s\n%s\n' \
    "$AH_FAKE_ZFS_LEGACY_SNAPSHOT" \
    "$AH_FAKE_ZFS_LEGACY_WRONG_SNAPSHOT" \
    "$AH_FAKE_ZFS_UNRELATED@manual"
elif [ "$1" = "list" ] && [ "$*" = "list -H -t filesystem -o name" ]; then
  if [ "${AH_FAKE_ZFS_MODE:-normal}" = "legacy_inventory_failure" ]; then
    exit 1
  fi
  printf '%s\n%s\n%s\n' \
    "$AH_FAKE_ZFS_LEGACY_CLONE" \
    "$AH_FAKE_ZFS_LEGACY_WRONG_CLONE" \
    "$AH_FAKE_ZFS_UNRELATED"
elif [ "$1" = "get" ] && [ "$*" = "get -H -p -o value origin $AH_FAKE_ZFS_LEGACY_CLONE" ]; then
  if [ "${AH_FAKE_ZFS_MODE:-normal}" = "legacy_origin_failure" ]; then
    exit 1
  fi
  printf '%s\n' "$AH_FAKE_ZFS_LEGACY_SNAPSHOT"
elif [ "$1" = "get" ] && [ "$*" = "get -H -p -o value origin $AH_FAKE_ZFS_LEGACY_WRONG_CLONE" ]; then
  printf '%s@manual\n' "$AH_FAKE_ZFS_UNRELATED"
elif [ "$1" = "get" ] && [ "$*" = "get -H -p -o value origin $AH_FAKE_ZFS_SP_CLONE" ]; then
  if [ "${AH_FAKE_ZFS_MODE:-normal}" = "origin_failure" ]; then
    exit 1
  fi
  printf '%s@clean-build\n' "$AH_FAKE_ZFS_SP_ROOT"
elif [ "$1" = "get" ] && [ "$*" = "get -H -p -o value origin $AH_FAKE_ZFS_SP_WRONG_CLONE" ]; then
  printf '%s@manual\n' "$AH_FAKE_ZFS_UNRELATED"
elif [ "$1" = "get" ] && [ "$*" = "get -H -p -o value origin $AH_FAKE_ZFS_SANDBOX_CLONE" ]; then
  printf '%s@workspace_test\n' "$AH_FAKE_ZFS_SANDBOX_ROOT"
elif [ "$1" = "get" ] && [ "$*" = "get -H -p -o value origin $AH_FAKE_ZFS_FAILURE_CLONE" ]; then
  printf '%s@workspace_test\n' "$AH_FAKE_ZFS_FAILURE_ROOT"
elif [ "$1" = "list" ] && [[ "$*" == "list -H -p -r -t filesystem -o name $AH_FAKE_ZFS_PARENT" ]]; then
  if [ "${AH_FAKE_ZFS_MODE:-normal}" = "inventory_failure" ]; then
    exit 1
  elif [ "${AH_FAKE_ZFS_MODE:-normal}" = "failure" ]; then
    printf '%s\n%s\n%s\n' \
      "$AH_FAKE_ZFS_PARENT" \
      "$AH_FAKE_ZFS_FAILURE_ROOT" \
      "$AH_FAKE_ZFS_FAILURE_CLONE"
  else
    printf '%s\n%s\n%s\n%s\n%s\n%s\n%s\n' \
      "$AH_FAKE_ZFS_PARENT" \
      "$AH_FAKE_ZFS_SP_ROOT" \
      "$AH_FAKE_ZFS_SP_CLONE" \
      "$AH_FAKE_ZFS_SP_WRONG_CLONE" \
      "$AH_FAKE_ZFS_SANDBOX_ROOT" \
      "$AH_FAKE_ZFS_SANDBOX_CLONE" \
      "$AH_FAKE_ZFS_UNRELATED"
  fi
elif [ "$1" = "list" ] && [[ "$*" == list\ -H\ -p\ -r\ -t\ filesystem,snapshot\ -o\ name\ * ]]; then
  if [ "${!#}" != "$AH_FAKE_ZFS_PARENT" ]; then
    exit 1
  elif [ "${AH_FAKE_ZFS_MODE:-normal}" = "inventory_failure" ]; then
    exit 1
  elif [ "${AH_FAKE_ZFS_MODE:-normal}" = "failure" ]; then
    printf '%s\n%s\n%s@workspace_test\n%s\n' \
      "$AH_FAKE_ZFS_PARENT" \
      "$AH_FAKE_ZFS_FAILURE_ROOT" \
      "$AH_FAKE_ZFS_FAILURE_ROOT" \
      "$AH_FAKE_ZFS_FAILURE_CLONE"
  else
    printf '%s\n%s\n%s@clean-build\n%s\n%s\n%s\n%s@workspace_test\n%s\n%s\n' \
      "$AH_FAKE_ZFS_PARENT" \
      "$AH_FAKE_ZFS_SP_ROOT" \
      "$AH_FAKE_ZFS_SP_ROOT" \
      "$AH_FAKE_ZFS_SP_CLONE" \
      "$AH_FAKE_ZFS_SP_WRONG_CLONE" \
      "$AH_FAKE_ZFS_SANDBOX_ROOT" \
      "$AH_FAKE_ZFS_SANDBOX_ROOT" \
      "$AH_FAKE_ZFS_SANDBOX_CLONE" \
      "$AH_FAKE_ZFS_UNRELATED"
  fi
elif [ "$1" = "destroy" ] && [ "${AH_FAKE_ZFS_FAIL_DESTROY:-}" = "${2:-}" ]; then
  exit 1
elif [ "$1" = "destroy" ] || [ "$1" = "unmount" ]; then
  exit 0
else
  exit 1
fi
EOF
chmod +x "$TMP_ROOT/bin/zfs"

export PATH="$TMP_ROOT/bin:$PATH"
export AH_ZFS_TEST_CLEANUP_NO_SUDO=1
# shellcheck source=../lib/zfs-test-cleanup.sh
source "$REPO_ROOT/scripts/lib/zfs-test-cleanup.sh"

if ! cleanup_legacy_zfs_workspace_pairs_exact "$AH_FAKE_ZFS_PARENT" \
  >>"$AH_FAKE_ZFS_LOG" 2>&1; then
  fail "legacy cleanup unexpectedly failed"
fi
if ! cleanup_scoped_zfs_test_residue_exact "$AH_FAKE_ZFS_PARENT" \
  >>"$AH_FAKE_ZFS_LOG" 2>&1; then
  fail "scoped cleanup unexpectedly failed"
fi

if grep -Eq $'zfs\tdestroy\t-[rR](\t|$)' "$AH_FAKE_ZFS_LOG"; then
  fail "recursive ZFS destroy was invoked"
fi

for target in \
  "$AH_FAKE_ZFS_LEGACY_CLONE" \
  "$AH_FAKE_ZFS_LEGACY_SNAPSHOT" \
  "$AH_FAKE_ZFS_SP_CLONE" \
  "$AH_FAKE_ZFS_SP_ROOT@clean-build" \
  "$AH_FAKE_ZFS_SP_ROOT" \
  "$AH_FAKE_ZFS_SANDBOX_CLONE" \
  "$AH_FAKE_ZFS_SANDBOX_ROOT@workspace_test" \
  "$AH_FAKE_ZFS_SANDBOX_ROOT"; do
  grep -Fqx $'zfs\tdestroy\t'"$target" "$AH_FAKE_ZFS_LOG" ||
    fail "missing exact destroy for $target"
done

if grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_UNRELATED" "$AH_FAKE_ZFS_LOG" ||
  grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_PARENT" "$AH_FAKE_ZFS_LOG" ||
  grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_SP_WRONG_CLONE" "$AH_FAKE_ZFS_LOG" ||
  grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_LEGACY_WRONG_CLONE" "$AH_FAKE_ZFS_LOG"; then
  fail "cleanup escaped a recognized test scope"
fi

legacy_clone_line="$(grep -nF $'zfs\tdestroy\t'"$AH_FAKE_ZFS_LEGACY_CLONE" "$AH_FAKE_ZFS_LOG" | cut -d: -f1)"
legacy_snapshot_line="$(grep -nF $'zfs\tdestroy\t'"$AH_FAKE_ZFS_LEGACY_SNAPSHOT" "$AH_FAKE_ZFS_LOG" | cut -d: -f1)"
[ "$legacy_clone_line" -lt "$legacy_snapshot_line" ] ||
  fail "legacy origin was attempted before its clone"

sp_clone_line="$(grep -nF $'zfs\tdestroy\t'"$AH_FAKE_ZFS_SP_CLONE" "$AH_FAKE_ZFS_LOG" | cut -d: -f1)"
sp_snapshot_line="$(grep -nF $'zfs\tdestroy\t'"$AH_FAKE_ZFS_SP_ROOT@clean-build" "$AH_FAKE_ZFS_LOG" | cut -d: -f1)"
[ "$sp_clone_line" -lt "$sp_snapshot_line" ] ||
  fail "starting-point origin was attempted before its clone"

: >"$AH_FAKE_ZFS_LOG"
export AH_FAKE_ZFS_MODE=failure
export AH_FAKE_ZFS_FAIL_DESTROY="$AH_FAKE_ZFS_FAILURE_CLONE"
if cleanup_scoped_zfs_test_residue_exact "$AH_FAKE_ZFS_PARENT" >>"$AH_FAKE_ZFS_LOG" 2>&1; then
  fail "failed exact clone deletion was reported as successful cleanup"
fi
grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_FAILURE_CLONE" "$AH_FAKE_ZFS_LOG" ||
  fail "failure-propagation case did not attempt the exact clone"
if grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_FAILURE_ROOT@workspace_test" "$AH_FAKE_ZFS_LOG" ||
  grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_FAILURE_ROOT" "$AH_FAKE_ZFS_LOG"; then
  fail "failure-propagation case attempted origin or parent after clone failure"
fi

: >"$AH_FAKE_ZFS_LOG"
export AH_FAKE_ZFS_MODE=inventory_failure
unset AH_FAKE_ZFS_FAIL_DESTROY
if destroy_zfs_test_tree_exact "$AH_FAKE_ZFS_SP_ROOT" "$AH_FAKE_ZFS_PARENT" \
  >>"$AH_FAKE_ZFS_LOG" 2>&1; then
  fail "failed exact-tree inventory was reported as successful cleanup"
fi
if cleanup_scoped_zfs_test_residue_exact "$AH_FAKE_ZFS_PARENT" >>"$AH_FAKE_ZFS_LOG" 2>&1; then
  fail "failed scoped inventory was reported as successful cleanup"
fi
if grep -Fq $'zfs\tdestroy\t' "$AH_FAKE_ZFS_LOG"; then
  fail "inventory failure reached a destructive command"
fi

: >"$AH_FAKE_ZFS_LOG"
export AH_FAKE_ZFS_MODE=origin_failure
if cleanup_scoped_zfs_test_residue_exact "$AH_FAKE_ZFS_PARENT" >>"$AH_FAKE_ZFS_LOG" 2>&1; then
  fail "failed clone-origin lookup was reported as successful cleanup"
fi
if grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_SP_CLONE" "$AH_FAKE_ZFS_LOG" ||
  grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_SP_ROOT@clean-build" "$AH_FAKE_ZFS_LOG" ||
  grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_SP_ROOT" "$AH_FAKE_ZFS_LOG"; then
  fail "origin lookup failure did not preserve its exact candidate scope"
fi

: >"$AH_FAKE_ZFS_LOG"
export AH_FAKE_ZFS_MODE=legacy_inventory_failure
if cleanup_legacy_zfs_workspace_pairs_exact "$AH_FAKE_ZFS_PARENT" \
  >>"$AH_FAKE_ZFS_LOG" 2>&1; then
  fail "failed legacy inventory was reported as successful cleanup"
fi
if grep -Fq $'zfs\tdestroy\t' "$AH_FAKE_ZFS_LOG"; then
  fail "legacy inventory failure reached a destructive command"
fi

: >"$AH_FAKE_ZFS_LOG"
export AH_FAKE_ZFS_MODE=legacy_origin_failure
if cleanup_legacy_zfs_workspace_pairs_exact "$AH_FAKE_ZFS_PARENT" \
  >>"$AH_FAKE_ZFS_LOG" 2>&1; then
  fail "failed legacy origin lookup was reported as successful cleanup"
fi
if grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_LEGACY_CLONE" "$AH_FAKE_ZFS_LOG" ||
  grep -Fqx $'zfs\tdestroy\t'"$AH_FAKE_ZFS_LEGACY_SNAPSHOT" "$AH_FAKE_ZFS_LOG"; then
  fail "legacy origin lookup failure did not preserve its exact pair"
fi

echo "ZFS cleanup scope test passed"
