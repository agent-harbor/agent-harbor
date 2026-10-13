#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Regression test for scripts/lib/windows-search-path.sh — the normalization
# scripts/run-test-suite.sh applies to PATH on Windows so cmd.exe can still
# search it (agent-harbor-pm `issues/2026-10-12-the-backstore-lifecycle-tests-
# sandboxed-cmd-cannot-find-ping-under-nextest.md`).
#
# Pins:
#   1. duplicates (as Windows compares entries: case, `/` vs `\`, trailing
#      separator) are dropped, first occurrence and order kept;
#   2. entries naming no directory are dropped, except under the keep root;
#   3. end to end, an over-long PATH whose excess is duplicates and missing
#      entries — which makes cmd.exe report "'where' is not recognized" —
#      comes back searchable.
# Off Windows the function must be the identity (no cygpath, no change).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
mkdir -p "$LOG_DIR"
LOG="$LOG_DIR/windows-search-path-$$.log"
: >"$LOG"
TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "$TMP_ROOT"' EXIT

fail() {
  echo "FAIL: $1" >&2
  echo "windows-search-path test log: $LOG ($(wc -c <"$LOG" | tr -d ' ') bytes)" >&2
  exit 1
}

# shellcheck source=../lib/windows-search-path.sh
source "$REPO_ROOT/scripts/lib/windows-search-path.sh"

case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) is_windows=1 ;;
*) is_windows=0 ;;
esac

if ((!is_windows)); then
  input="/usr/bin:/usr/bin:/nonexistent-ah-test"
  out="$(ah_windows_search_path_normalize "$input" 2>>"$LOG")"
  [[ "$out" == "$input" ]] || fail "off Windows the PATH must be unchanged: '$out'"
  echo "PASS: windows-search-path (identity off Windows)"
  exit 0
fi

# ── 1 + 2: duplicates and missing entries ──────────────────────────────────
mkdir -p "$TMP_ROOT/Alpha" "$TMP_ROOT/beta" "$TMP_ROOT/checkout"
alpha="$TMP_ROOT/Alpha"
beta="$TMP_ROOT/beta"
root="$TMP_ROOT/checkout"
alpha_win="$(cygpath -w "$alpha")"
# The same directory as Alpha, spelled the way another layer might: upper
# case, forward slashes, trailing separator — still MSYS form, as PATH is.
alpha_other="$(cygpath -u "${alpha_win^^}")/"
system32="$(cygpath -u "$SYSTEMROOT")/System32"
input="$alpha:$beta:$alpha_other:$TMP_ROOT/missing-outside:$root/node_modules/.bin:$system32:$beta"
expected="$alpha:$beta:$root/node_modules/.bin:$system32"
out="$(ah_windows_search_path_normalize "$input" "$root" 2>>"$LOG")"
{
  echo "input:    $input"
  echo "expected: $expected"
  echo "got:      $out"
} >>"$LOG"
[[ "$out" == "$expected" ]] || fail "duplicate/missing normalization: got '$out', expected '$expected'"

# A drive-qualified keep root (what `git rev-parse --show-toplevel` prints).
out="$(ah_windows_search_path_normalize "$input" "$(cygpath -m "$root")" 2>>"$LOG")"
[[ "$out" == "$expected" ]] || fail "drive-qualified keep root: got '$out', expected '$expected'"

# ── 3: an over-long PATH cmd.exe cannot search comes back searchable ───────
cmd_exe="$(cygpath -u "$COMSPEC")"
cmd_finds_where() {
  # `//d //c`: MSYS would rewrite a bare `/d` into the path `D:/`.
  PATH="$1" "$cmd_exe" //d //c "where where" >>"$LOG" 2>&1
}
long="$system32"
i=0
while ((${#long} <= AH_CMD_EXE_MAX_SEARCHABLE_PATH_CHARS + 200)); do
  long+=":$TMP_ROOT/a-directory-that-was-registered-on-path-and-later-removed-$i:$system32"
  i=$((i + 1))
done
if cmd_finds_where "$long"; then
  fail "precondition: cmd.exe still searched a ${#long}-character PATH; this host's limit is not the one the test pins"
fi
normalized="$(ah_windows_search_path_normalize "$long" "$root" 2>>"$LOG")"
[[ "$normalized" == "$system32" ]] || fail "over-long PATH normalized to '$normalized', expected '$system32'"
cmd_finds_where "$normalized" || fail "cmd.exe cannot search the normalized PATH '$normalized'"

echo "PASS: windows-search-path"
