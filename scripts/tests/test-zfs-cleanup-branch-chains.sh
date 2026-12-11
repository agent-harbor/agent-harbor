#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cleanup_branch_zfs_workspace_chains_exact removes exactly the test tree's
# `-ah_branch_*` clones (nested ones included), their origin snapshots and the
# unused retained-snapshot allocations, deepest first, and preserves a clone
# of anything else together with everything cloned from it
# (issues/2026-12-06-zfs-test-suites-leave-their-branch-clones-and-snapshots-on-the-shared-test-dataset.org).
# The `zfs` here is a stand-in that answers from a fixed inventory and logs
# every call, so nothing real is touched.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TMP_ROOT="$(mktemp -d)"
LOG_DIR="$REPO_ROOT/target/test-logs"
AH_FAKE_ZFS_LOG="$LOG_DIR/zfs-cleanup-branch-chains-$$.log"
mkdir -p "$LOG_DIR" "$TMP_ROOT/bin"
: >"$AH_FAKE_ZFS_LOG"
trap 'rm -rf "$TMP_ROOT"' EXIT

fail() {
  local size
  size="$(wc -c <"$AH_FAKE_ZFS_LOG" | tr -d ' ')"
  echo "FAIL: $1" >&2
  echo "ZFS cleanup test log: $AH_FAKE_ZFS_LOG ($size bytes)" >&2
  exit 1
}

P="rpool/AH_test_zfs/test_dataset"
export AH_FAKE_ZFS_LOG P
# A plain branch and its origin.
export C1="$P-ah_branch_branch-aaaa" C1_ORIGIN="$P@ah_snapshot_branch-aaaa"
# A branch with two nested children: one from a branch snapshot of it, one
# from a retained snapshot of it.
export C2="$P-ah_branch_branch-bbbb" C2_ORIGIN="$P@ah_snapshot_branch-bbbb"
export N1="$C2-ah_branch_branch-cccc" N1_ORIGIN="$C2@ah_snapshot_branch-cccc"
export N2="$C2-ah_branch_branch-dddd" N2_ORIGIN="$C2@ah_snapshot_retained-snapshot-ah_1_2_0"
# Retained allocations of the dataset: one nothing uses, one something does.
export R_UNUSED="$P@ah_snapshot_retained-snapshot-ah_9_9_0"
export R_USED="$P@ah_snapshot_retained-snapshot-ah_8_8_0"
# A branch-looking clone of something else, and a clone of that clone.
export W="$P-ah_branch_branch-wrong" W_ORIGIN="other/dataset@manual"
export WN="$W-ah_branch_branch-eeee" WN_ORIGIN="$W@ah_snapshot_branch-eeee"
export UNRELATED="$P/unrelated"

cat >"$TMP_ROOT/bin/zfs" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'zfs' >>"$AH_FAKE_ZFS_LOG"
printf '\t%s' "$@" >>"$AH_FAKE_ZFS_LOG"
printf '\n' >>"$AH_FAKE_ZFS_LOG"
mode="${AH_FAKE_ZFS_MODE:-normal}"
case "$*" in
"list -H -o name $P") printf '%s\n' "$P" ;;
"list -H -t snapshot -o name")
  [ "$mode" != snapshot_inventory_failure ] || exit 1
  printf '%s\n' "$C1_ORIGIN" "$C2_ORIGIN" "$N1_ORIGIN" "$N2_ORIGIN" \
    "$R_UNUSED" "$R_USED" "$WN_ORIGIN" "$UNRELATED@manual" "$C2@ah_snapshot_branch-cccc-other"
  ;;
"list -H -t filesystem -o name")
  printf '%s\n' "$P" "$C1" "$C2" "$N1" "$N2" "$W" "$WN" "$UNRELATED" "other/dataset"
  ;;
"get -H -p -o value origin $C1") printf '%s\n' "$C1_ORIGIN" ;;
"get -H -p -o value origin $C2") printf '%s\n' "$C2_ORIGIN" ;;
"get -H -p -o value origin $N1") printf '%s\n' "$N1_ORIGIN" ;;
"get -H -p -o value origin $N2")
  [ "$mode" != origin_failure ] || exit 1
  printf '%s\n' "$N2_ORIGIN"
  ;;
"get -H -p -o value origin $W") printf '%s\n' "$W_ORIGIN" ;;
"get -H -p -o value origin $WN") printf '%s\n' "$WN_ORIGIN" ;;
"get -H -p -o value clones $R_USED") printf '%s\n' "other/clone" ;;
"get -H -p -o value clones "*) printf '\n' ;;
destroy\ -*) exit 1 ;;
"destroy ${AH_FAKE_ZFS_FAIL_DESTROY:-<none>}") exit 1 ;;
destroy\ * | unmount\ *) exit 0 ;;
*) exit 1 ;;
esac
EOF
chmod +x "$TMP_ROOT/bin/zfs"

export PATH="$TMP_ROOT/bin:$PATH"
export AH_ZFS_TEST_CLEANUP_NO_SUDO=1
# shellcheck source=../lib/zfs-test-cleanup.sh
source "$REPO_ROOT/scripts/lib/zfs-test-cleanup.sh"

destroyed() { grep -Fqx $'zfs\tdestroy\t'"$1" "$AH_FAKE_ZFS_LOG"; }
line_of() { grep -nFx $'zfs\tdestroy\t'"$1" "$AH_FAKE_ZFS_LOG" | head -1 | cut -d: -f1; }
before() {
  local a b
  a="$(line_of "$1")"
  b="$(line_of "$2")"
  [ -n "$a" ] && [ -n "$b" ] && [ "$a" -lt "$b" ] || fail "$1 was not destroyed before $2"
}

cleanup_branch_zfs_workspace_chains_exact "$P" >>"$AH_FAKE_ZFS_LOG" 2>&1 ||
  fail "branch-chain cleanup unexpectedly failed"

grep -Eq $'zfs\tdestroy\t-' "$AH_FAKE_ZFS_LOG" && fail "a flagged (recursive) destroy was invoked"
for target in "$C1" "$C1_ORIGIN" "$C2" "$C2_ORIGIN" "$N1" "$N1_ORIGIN" "$N2" "$N2_ORIGIN" \
  "$R_UNUSED" "$C2@ah_snapshot_branch-cccc-other"; do
  destroyed "$target" || fail "missing exact destroy for $target"
done
for target in "$P" "$W" "$WN" "$WN_ORIGIN" "$R_USED" "$UNRELATED" "$UNRELATED@manual" \
  "other/dataset"; do
  destroyed "$target" && fail "cleanup destroyed $target, which is not test branch residue"
done
before "$N1" "$N1_ORIGIN"
before "$N2" "$N2_ORIGIN"
before "$N1_ORIGIN" "$C2"
before "$N2_ORIGIN" "$C2"
before "$C2" "$C2_ORIGIN"
before "$C1" "$C1_ORIGIN"
grep -q "Preserving branch-looking ZFS test clone $W " "$AH_FAKE_ZFS_LOG" ||
  fail "the unrelated clone was not reported as preserved"

# A clone that cannot be destroyed keeps its origin and fails the cleanup.
: >"$AH_FAKE_ZFS_LOG"
export AH_FAKE_ZFS_FAIL_DESTROY="$C1"
cleanup_branch_zfs_workspace_chains_exact "$P" >>"$AH_FAKE_ZFS_LOG" 2>&1 &&
  fail "a failed clone destroy was reported as a successful cleanup"
destroyed "$C1_ORIGIN" && fail "the origin of a clone that could not be destroyed was destroyed"
unset AH_FAKE_ZFS_FAIL_DESTROY

# A failed origin lookup fails the cleanup and leaves that clone (and the
# snapshot it hangs from) alone.
: >"$AH_FAKE_ZFS_LOG"
export AH_FAKE_ZFS_MODE=origin_failure
cleanup_branch_zfs_workspace_chains_exact "$P" >>"$AH_FAKE_ZFS_LOG" 2>&1 &&
  fail "a failed origin lookup was reported as a successful cleanup"
destroyed "$N2" && fail "a clone whose origin could not be read was destroyed"

# An inventory that cannot be read destroys nothing.
: >"$AH_FAKE_ZFS_LOG"
export AH_FAKE_ZFS_MODE=snapshot_inventory_failure
cleanup_branch_zfs_workspace_chains_exact "$P" >>"$AH_FAKE_ZFS_LOG" 2>&1 &&
  fail "a failed snapshot inventory was reported as a successful cleanup"
grep -Fq $'zfs\tdestroy\t' "$AH_FAKE_ZFS_LOG" && fail "an inventory failure reached a destroy"

echo "ZFS branch-chain cleanup test passed"
