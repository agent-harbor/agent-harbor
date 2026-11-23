#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Regression test for the native-dataset step of cleanup-test-filesystems.sh:
# an empty, childless test tree is reused, not counted as residue.
#
# The bug (issues/2026-11-23-a-branch-view-captures-the-zfs-test-trees-mounts-
# and-the-exact-cleanup-then-refuses-an-empty-test-tree-it-cannot-destroy.org):
# a live `ah branch exec` session's private mount namespace still held the
# freshly recreated, EMPTY `AH_test_zfs` tree mounted, every exact `zfs destroy`
# answered EBUSY, and `just clean-restart-ah-fs-snapshots-daemon` failed in
# every worktree on the host with "exact ZFS test cleanup left residue" --
# although there was nothing to clean. create-test-filesystems.sh reuses an
# existing tree, so destroying the baseline tree buys nothing.
#
# Contract under test, `cleanup_native_zfs_test_tree_exact <native-root>` in
# scripts/lib/zfs-test-cleanup.sh, which the entrypoint's native step calls in
# place of a bare destroy_zfs_test_tree_exact:
#   - The tree is "baseline" when it is exactly <root> and <root>/test_dataset,
#     with no other descendant, no snapshot anywhere in it and so no clone of
#     one. It "holds no data" when, after each dataset has been mounted in the
#     cleanup's own namespace (`zfs mount`, as create-test-filesystems.sh's
#     ah_mount_native_test_dataset does), <root>'s mountpoint holds only the
#     `test_dataset` directory and test_dataset's mountpoint is empty.
#   - Baseline and empty: keep it, print one line saying the empty test tree
#     was reused (it must contain "reus", any case, and the root's name),
#     issue no `zfs destroy`, return 0.
#   - Anything else is residue: destroy_zfs_test_tree_exact, failing as today
#     when that destroy fails.
#
# Why the library function and not the entrypoint: cleanup-test-filesystems.sh
# also tears down Btrfs and puts /run/wrappers/bin ahead of PATH, so on a host
# with /dev/loop99 it would run the real `sudo losetup -d`. The test therefore
# sources the library with recording stubs for `zfs` and `sudo` first on PATH.
#
# The fake zfs keeps a small state directory. A dataset's mountpoint shows its
# content only while it is mounted -- `zfs mount` moves the content in and
# `zfs unmount` moves it back out -- so an implementation that inspects the
# directory without mounting first sees it empty and fails the data cases. A
# mount also covers what its mountpoint held before, so data the parent keeps
# under test_dataset's mountpoint is visible only until test_dataset is mounted.
#
# AH_ZFS_NATIVE_CLEANUP_FN runs the cases against another function, e.g.
# `destroy_zfs_test_tree_exact` to see what today's native step does.

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LIB="$REPO_ROOT/scripts/lib/zfs-test-cleanup.sh"
LOG_DIR="$REPO_ROOT/target/test-logs"
TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/zfs-cleanup-empty-tree.XXXXXX")"
CLEANUP_FN="${AH_ZFS_NATIVE_CLEANUP_FN:-cleanup_native_zfs_test_tree_exact}"
mkdir -p "$LOG_DIR" "$TMP_ROOT/bin"
LOG_FILE="$(mktemp "$LOG_DIR/zfs-cleanup-empty-tree.XXXXXX")"
trap 'chmod -R u+rwx "$TMP_ROOT" 2>/dev/null; rm -rf "$TMP_ROOT"' EXIT

FAILURES=0
fail_case() {
  echo "FAIL: $1" >&2
  FAILURES=$((FAILURES + 1))
}

export AH_FAKE_ZFS_STATE="$TMP_ROOT/state"
export AH_FAKE_ZFS_CALLS="$TMP_ROOT/calls.log"
# A pool name no host has, so the holder report's /proc scan matches nothing real.
ROOT_DS="ah_fake_test_pool/AH_test_zfs"
CHILD_DS="$ROOT_DS/test_dataset"
MNT="$TMP_ROOT/mnt"
ROOT_MP="$MNT/AH_test_zfs"
CHILD_MP="$ROOT_MP/test_dataset"

# ---------------------------------------------------------------------------
# Fake zfs. State:
#   datasets   lines "name<TAB>mountpoint<TAB>origin[<TAB>type]" (type defaults
#              to filesystem)
#   snapshots  lines "dataset@snap"
#   mounted/<name with / as %>     present while mounted
#   hidden/<name with / as %>/     content shown at the mountpoint when mounted
#   under/<name with / as %>/      what the mountpoint held before the mount
# AH_FAKE_ZFS_BUSY=1 makes every destroy fail with EBUSY, as a mount held in
# another namespace does.
cat >"$TMP_ROOT/bin/zfs" <<'EOF'
#!/usr/bin/env bash
set -uo pipefail
S="$AH_FAKE_ZFS_STATE"
{ printf 'zfs'; printf '\t%s' "$@"; printf '\n'; } >>"$AH_FAKE_ZFS_CALLS"

key() { printf '%s' "${1//\//%}"; }
ds_exists() { awk -F'\t' -v n="$1" '$1 == n { f = 1 } END { exit !f }' "$S/datasets"; }
snap_exists() { grep -Fqx -- "$1" "$S/snapshots"; }
ds_field() { awk -F'\t' -v n="$1" -v c="$2" '$1 == n { print $c }' "$S/datasets"; }
is_mounted() { [ -e "$S/mounted/$(key "$1")" ]; }

all_names() {
  { cut -f1 "$S/datasets"; cat "$S/snapshots"; } | LC_ALL=C sort
}

type_of() {
  local t
  case "$1" in
  *@*) echo snapshot ;;
  *)
    t="$(ds_field "$1" 4)"
    echo "${t:-filesystem}"
    ;;
  esac
}

type_ok() {
  local t="$1" types="$2"
  case ",$types," in *",all,"* | *",$t,"*) return 0 ;; esac
  return 1
}

# depth of $2 below $1 (0 = itself), or -1 when not under it
depth_below() {
  local root="$1" name="$2" ds rest d
  ds="${name%%@*}"
  if [ "$ds" = "$root" ]; then
    d=0
  elif [[ "$ds" == "$root"/* ]]; then
    rest="${ds#"$root"/}"
    d=$(($(printf '%s' "$rest" | tr -cd '/' | wc -c) + 1))
  else
    echo -1
    return
  fi
  [[ "$name" == *@* ]] && d=$((d + 1))
  echo "$d"
}

prop() {
  local name="$1" p="$2" t
  t="$(type_of "$name")"
  case "$p" in
  name) echo "$name" ;;
  type) echo "$t" ;;
  mountpoint)
    if [ "$t" = snapshot ]; then echo -; else ds_field "$name" 2; fi ;;
  mounted)
    if [ "$t" = snapshot ]; then echo -; elif is_mounted "$name"; then echo yes; else echo no; fi ;;
  canmount) if [ "$t" = snapshot ]; then echo -; else echo noauto; fi ;;
  origin)
    if [ "$t" = snapshot ]; then echo -; else
      local o; o="$(ds_field "$name" 3)"; echo "${o:--}"
    fi ;;
  clones)
    if [ "$t" = snapshot ]; then
      awk -F'\t' -v s="$name" '$3 == s { printf "%s%s", sep, $1; sep = "," } END { print "" }' "$S/datasets"
    else
      echo -
    fi ;;
  used | referenced | refer) echo 24K ;;
  available | avail) echo 7.9G ;;
  *) echo - ;;
  esac
}

# Select rows for list/get: $1 types, $2 recurse (0/1), $3 max depth (-1 = none)
select_rows() {
  local types="$1" recurse="$2" maxd="$3" target name d
  shift 3
  if [ "$#" -eq 0 ]; then
    while IFS= read -r name; do
      type_ok "$(type_of "$name")" "$types" && echo "$name"
    done < <(all_names)
    return 0
  fi
  for target in "$@"; do
    if [[ "$target" == *@* ]]; then
      snap_exists "$target" || { echo "cannot open '$target': dataset does not exist" >&2; return 1; }
      echo "$target"
      continue
    fi
    ds_exists "$target" || { echo "cannot open '$target': dataset does not exist" >&2; return 1; }
    while IFS= read -r name; do
      d="$(depth_below "$target" "$name")"
      [ "$d" -ge 0 ] || continue
      if [ "$d" -gt 0 ]; then
        [ "$recurse" = 1 ] || continue
        [ "$maxd" -lt 0 ] || [ "$d" -le "$maxd" ] || continue
      fi
      # Like zfs: an explicit target is shown whatever -t says.
      if [ "$d" -eq 0 ] || type_ok "$(type_of "$name")" "$types"; then echo "$name"; fi
    done < <(all_names)
  done
}

cmd="${1:-}"
shift || true
case "$cmd" in
list)
  types=filesystem recurse=0 maxd=-1 fields=name,used,available,referenced,mountpoint
  OPTIND=1
  while getopts "Hprd:t:o:s:S:" opt; do
    case "$opt" in
    r) recurse=1 ;;
    d) recurse=1 maxd="$OPTARG" ;;
    t) types="$OPTARG" ;;
    o) fields="$OPTARG" ;;
    *) ;;
    esac
  done
  shift $((OPTIND - 1))
  rows="$(select_rows "$types" "$recurse" "$maxd" "$@")" || exit 1
  while IFS= read -r name; do
    [ -n "$name" ] || continue
    line="" sep=""
    IFS=, read -ra fs <<<"$fields"
    for f in "${fs[@]}"; do line="$line$sep$(prop "$name" "$f")"; sep=$'\t'; done
    printf '%s\n' "$line"
  done <<<"$rows"
  ;;
get)
  types=all recurse=0 maxd=-1 fields=name,property,value,source
  OPTIND=1
  while getopts "Hprd:t:o:s:" opt; do
    case "$opt" in
    r) recurse=1 ;;
    d) recurse=1 maxd="$OPTARG" ;;
    t) types="$OPTARG" ;;
    o) fields="$OPTARG" ;;
    *) ;;
    esac
  done
  shift $((OPTIND - 1))
  props="${1:-}"
  shift || true
  rows="$(select_rows "$types" "$recurse" "$maxd" "$@")" || exit 1
  IFS=, read -ra ps <<<"$props"
  IFS=, read -ra fs <<<"$fields"
  while IFS= read -r name; do
    [ -n "$name" ] || continue
    for p in "${ps[@]}"; do
      line="" sep=""
      for f in "${fs[@]}"; do
        case "$f" in
        name) v="$name" ;;
        property) v="$p" ;;
        value) v="$(prop "$name" "$p")" ;;
        source) v=- ;;
        *) v=- ;;
        esac
        line="$line$sep$v"
        sep=$'\t'
      done
      printf '%s\n' "$line"
    done
  done <<<"$rows"
  ;;
mount)
  if [ "$#" -eq 0 ]; then
    for m in "$S"/mounted/*; do
      [ -e "$m" ] || continue
      n="$(basename "$m")"; n="${n//%//}"
      printf '%s\t%s\n' "$n" "$(ds_field "$n" 2)"
    done
    exit 0
  fi
  ds="${!#}"
  ds_exists "$ds" || { echo "cannot open '$ds': dataset does not exist" >&2; exit 1; }
  if is_mounted "$ds"; then
    echo "cannot mount '$ds': filesystem already mounted" >&2
    exit 1
  fi
  mp="$(ds_field "$ds" 2)"
  mkdir -p "$mp"
  # What the mountpoint held before is covered by the mount, as on a real host.
  u="$S/under/$(key "$ds")"
  mkdir -p "$u"
  find "$mp" -mindepth 1 -maxdepth 1 -exec mv -t "$u" {} +
  h="$S/hidden/$(key "$ds")"
  if [ -d "$h" ]; then
    find "$h" -mindepth 1 -maxdepth 1 -exec mv -t "$mp" {} +
  fi
  : >"$S/mounted/$(key "$ds")"
  ;;
unmount | umount)
  ds="${!#}"
  ds_exists "$ds" || { echo "cannot open '$ds': dataset does not exist" >&2; exit 1; }
  is_mounted "$ds" || { echo "cannot unmount '$ds': not currently mounted" >&2; exit 1; }
  mp="$(ds_field "$ds" 2)"
  h="$S/hidden/$(key "$ds")"
  mkdir -p "$h"
  # Leave child mountpoint directories in place, as on a real host.
  while IFS= read -r entry; do
    child_mp=0
    while IFS=$'\t' read -r _ cmp _; do
      [ "$entry" = "$cmp" ] && child_mp=1
    done <"$S/datasets"
    [ "$child_mp" = 1 ] || mv -t "$h" "$entry"
  done < <(find "$mp" -mindepth 1 -maxdepth 1)
  u="$S/under/$(key "$ds")"
  if [ -d "$u" ]; then
    find "$u" -mindepth 1 -maxdepth 1 -exec mv -t "$mp" {} + 2>/dev/null || true
  fi
  rm -f "$S/mounted/$(key "$ds")"
  ;;
destroy)
  target="${!#}"
  case "$target" in -*) echo "fake zfs: destroy without an exact target" >&2; exit 2 ;; esac
  if [ "${AH_FAKE_ZFS_BUSY:-0}" = 1 ]; then
    echo "cannot destroy '$target': dataset is busy" >&2
    exit 1
  fi
  if [[ "$target" == *@* ]]; then
    grep -vFx -- "$target" "$S/snapshots" >"$S/snapshots.new" || true
    mv "$S/snapshots.new" "$S/snapshots"
  else
    awk -F'\t' -v n="$target" '$1 != n' "$S/datasets" >"$S/datasets.new"
    mv "$S/datasets.new" "$S/datasets"
    rm -f "$S/mounted/$(key "$target")"
  fi
  ;;
set | inherit) exit 0 ;;
*)
  echo "fake zfs: unsupported subcommand $cmd" >&2
  exit 1
  ;;
esac
EOF
chmod +x "$TMP_ROOT/bin/zfs"

# No escalation from a test: report_zfs_test_dataset_holders probes `sudo -n`.
cat >"$TMP_ROOT/bin/sudo" <<'EOF'
#!/usr/bin/env bash
echo "sudo: disabled in test" >&2
exit 1
EOF
chmod +x "$TMP_ROOT/bin/sudo"

# A fresh baseline tree: both datasets exist, unmounted (as on the host in the
# incident), with empty mountpoints. Extra state per case is added after this.
reset_tree() {
  chmod -R u+rwx "$MNT" 2>/dev/null || true
  rm -rf "$AH_FAKE_ZFS_STATE" "$MNT"
  mkdir -p "$AH_FAKE_ZFS_STATE/mounted" "$AH_FAKE_ZFS_STATE/hidden" \
    "$AH_FAKE_ZFS_STATE/under" "$CHILD_MP"
  printf '%s\t%s\t-\n%s\t%s\t-\n' "$ROOT_DS" "$ROOT_MP" "$CHILD_DS" "$CHILD_MP" \
    >"$AH_FAKE_ZFS_STATE/datasets"
  : >"$AH_FAKE_ZFS_STATE/snapshots"
  : >"$AH_FAKE_ZFS_CALLS"
}

hidden_dir() {
  local d="$AH_FAKE_ZFS_STATE/hidden/${1//\//%}"
  mkdir -p "$d"
  printf '%s' "$d"
}

CASE_OUT="$TMP_ROOT/case.out"
CASE_ERR="$TMP_ROOT/case.err"
CASE_RC=0

# Run the native step the way the entrypoint does: under `set -euo pipefail`,
# as the condition of an `if !`, so errexit is off inside the function.
run_cleanup() {
  CASE_RC=0
  PATH="$TMP_ROOT/bin:$PATH" AH_ZFS_TEST_CLEANUP_NO_SUDO=1 \
    bash -c 'set -euo pipefail
      source "$1"
      if ! declare -F "$2" >/dev/null; then
        echo "$2 is not defined by $1" >&2
        exit 127
      fi
      if ! "$2" "$3"; then
        exit 1
      fi' _ "$LIB" "$CLEANUP_FN" "$ROOT_DS" \
    >"$CASE_OUT" 2>"$CASE_ERR" || CASE_RC=$?
  {
    echo "--- case: $1 (rc=$CASE_RC)"
    echo "--- zfs calls:"
    cat "$AH_FAKE_ZFS_CALLS"
    echo "--- stdout:"
    cat "$CASE_OUT"
    echo "--- stderr:"
    cat "$CASE_ERR"
  } >>"$LOG_FILE"
  if grep -Eq $'zfs\tdestroy\t-[rR]' "$AH_FAKE_ZFS_CALLS"; then
    fail_case "$1: recursive zfs destroy was invoked"
  fi
}

destroy_issued() { grep -Fq $'zfs\tdestroy\t' "$AH_FAKE_ZFS_CALLS"; }
destroy_of() { grep -Fqx $'zfs\tdestroy\t'"$1" "$AH_FAKE_ZFS_CALLS"; }
reuse_line_count() { grep -i 'reus' "$CASE_OUT" | grep -Fc -- "$ROOT_DS" || true; }

# Common assertions for a tree that is real residue and whose destroy is busy.
expect_busy_residue() {
  local name="$1"
  destroy_issued || fail_case "$name: no zfs destroy was attempted"
  [ "$CASE_RC" -ne 0 ] || fail_case "$name: a destroy that failed EBUSY was reported as success"
  [ "$(reuse_line_count)" -eq 0 ] || fail_case "$name: residue was reported as a reused empty tree"
}

# (a) The incident: an empty baseline tree held busy elsewhere.
reset_tree
AH_FAKE_ZFS_BUSY=1 run_cleanup "a: empty baseline tree, destroy would be EBUSY"
[ "$CASE_RC" -eq 0 ] ||
  fail_case "a: cleanup of an empty baseline tree failed (rc=$CASE_RC): $(grep -m1 -E 'WARNING|not defined' "$CASE_ERR" || true)"
destroy_issued && fail_case "a: zfs destroy was issued for an empty baseline tree"
[ "$(reuse_line_count)" -eq 1 ] ||
  fail_case "a: expected exactly one line saying the empty test tree $ROOT_DS was reused, got: $(cat "$CASE_OUT")"
grep -Fqx $'zfs\tmount\t'"$ROOT_DS" "$AH_FAKE_ZFS_CALLS" ||
  fail_case "a: $ROOT_DS was not mounted before its contents were judged"
grep -Fqx $'zfs\tmount\t'"$CHILD_DS" "$AH_FAKE_ZFS_CALLS" ||
  fail_case "a: $CHILD_DS was not mounted before its contents were judged"
grep -q 'WARNING' "$CASE_ERR" &&
  fail_case "a: warnings printed for a reused tree: $(grep -m1 WARNING "$CASE_ERR")"

# (a2) Same, already mounted in this namespace.
reset_tree
: >"$AH_FAKE_ZFS_STATE/mounted/${ROOT_DS//\//%}"
: >"$AH_FAKE_ZFS_STATE/mounted/${CHILD_DS//\//%}"
AH_FAKE_ZFS_BUSY=1 run_cleanup "a2: empty baseline tree, already mounted here"
[ "$CASE_RC" -eq 0 ] || fail_case "a2: cleanup of a mounted empty baseline tree failed (rc=$CASE_RC)"
destroy_issued && fail_case "a2: zfs destroy was issued for an empty baseline tree"
[ "$(reuse_line_count)" -eq 1 ] || fail_case "a2: expected exactly one reuse line"

# (b) A file in test_dataset: data, so residue. It is visible only once mounted.
reset_tree
echo leftover >"$(hidden_dir "$CHILD_DS")/leftover.txt"
AH_FAKE_ZFS_BUSY=1 run_cleanup "b: file in test_dataset"
expect_busy_residue "b"
destroy_of "$CHILD_DS" || fail_case "b: exact destroy of $CHILD_DS not attempted"

# (b2) A file next to test_dataset in the parent.
reset_tree
echo leftover >"$(hidden_dir "$ROOT_DS")/stray.txt"
AH_FAKE_ZFS_BUSY=1 run_cleanup "b2: file in the parent dataset"
expect_busy_residue "b2"

# (c) Baseline plus a snapshot.
reset_tree
echo "$CHILD_DS@leftover" >"$AH_FAKE_ZFS_STATE/snapshots"
AH_FAKE_ZFS_BUSY=1 run_cleanup "c: snapshot in the tree"
expect_busy_residue "c"
destroy_of "$CHILD_DS@leftover" || fail_case "c: exact destroy of the snapshot not attempted"

# (d) Baseline plus an extra child dataset.
reset_tree
mkdir -p "$ROOT_MP/extra"
printf '%s\t%s\t-\n' "$ROOT_DS/extra" "$ROOT_MP/extra" >>"$AH_FAKE_ZFS_STATE/datasets"
AH_FAKE_ZFS_BUSY=1 run_cleanup "d: extra child dataset"
expect_busy_residue "d"
destroy_of "$ROOT_DS/extra" || fail_case "d: exact destroy of the extra child not attempted"

# (e) A snapshot with a clone outside the tree: residue, and the clone is not ours.
reset_tree
echo "$CHILD_DS@origin" >"$AH_FAKE_ZFS_STATE/snapshots"
printf '%s\t%s\t%s\n' "ah_fake_test_pool/elsewhere" "$MNT/elsewhere" "$CHILD_DS@origin" \
  >>"$AH_FAKE_ZFS_STATE/datasets"
AH_FAKE_ZFS_BUSY=1 run_cleanup "e: snapshot cloned outside the tree"
expect_busy_residue "e"
destroy_of "ah_fake_test_pool/elsewhere" && fail_case "e: a clone outside the test tree was destroyed"

# (b3) A file in the parent dataset under test_dataset's mountpoint: mounting
# test_dataset would hide it, so it must be seen before that mount.
reset_tree
mkdir -p "$(hidden_dir "$ROOT_DS")/test_dataset"
echo leftover >"$(hidden_dir "$ROOT_DS")/test_dataset/under-the-mount.txt"
AH_FAKE_ZFS_BUSY=1 run_cleanup "b3: file in the parent under test_dataset's mountpoint"
expect_busy_residue "b3"

# (d2) Baseline plus a volume: `-t filesystem` alone would not list it.
reset_tree
printf '%s\t-\t-\tvolume\n' "$ROOT_DS/vol" >>"$AH_FAKE_ZFS_STATE/datasets"
AH_FAKE_ZFS_BUSY=1 run_cleanup "d2: volume under the root"
expect_busy_residue "d2"

# (g) test_dataset mounted here while the parent is not: mounting the parent
# would cover test_dataset's mount, so its content cannot be judged.
# The parent's own `test_dataset` directory is what the mount then shows.
reset_tree
mkdir -p "$(hidden_dir "$ROOT_DS")/test_dataset"
: >"$AH_FAKE_ZFS_STATE/mounted/${CHILD_DS//\//%}"
echo leftover >"$CHILD_MP/leftover.txt"
AH_FAKE_ZFS_BUSY=1 run_cleanup "g: test_dataset mounted, parent not"
expect_busy_residue "g"

# (h) An unreadable test_dataset lists as nothing; that is not "empty".
if [ "$(id -u)" != 0 ]; then
  reset_tree
  : >"$AH_FAKE_ZFS_STATE/mounted/${ROOT_DS//\//%}"
  : >"$AH_FAKE_ZFS_STATE/mounted/${CHILD_DS//\//%}"
  echo leftover >"$CHILD_MP/leftover.txt"
  chmod 000 "$CHILD_MP"
  AH_FAKE_ZFS_BUSY=1 run_cleanup "h: unreadable test_dataset mountpoint"
  expect_busy_residue "h"
fi

# (f) Residue whose destroy succeeds still cleans up and reports success.
reset_tree
printf '%s\t%s\t-\n' "$ROOT_DS/extra" "$ROOT_MP/extra" >>"$AH_FAKE_ZFS_STATE/datasets"
run_cleanup "f: extra child dataset, destroy succeeds"
[ "$CASE_RC" -eq 0 ] || fail_case "f: successful exact destroy reported failure (rc=$CASE_RC)"
destroy_of "$ROOT_DS/extra" || fail_case "f: exact destroy of the extra child not attempted"

if [ "$FAILURES" -ne 0 ]; then
  size="$(wc -c <"$LOG_FILE" | tr -d ' ')"
  echo "ZFS empty-tree cleanup test: $FAILURES failure(s); log: $LOG_FILE ($size bytes)" >&2
  exit 1
fi
rm -f "$LOG_FILE"
echo "ZFS empty-tree cleanup test passed ($CLEANUP_FN)"
