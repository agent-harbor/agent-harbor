#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The sudoers installers' root steps (scripts/lib/root-owned-install.sh, used
# by scripts/manage-agent-iteration-sudoers.sh and
# scripts/manage-bpf-debug-sudoers.sh) must never run a tool found on the
# caller's PATH, which in a dev shell starts with directories the developer
# can write, and must install, verify and remove the root-owned copies the
# drop-ins name as documented.
#
# Every tool a root step uses (sh, install, visudo, mkdir, mv, rm, test, find,
# chmod, cat, rmdir, xargs), and sudo itself, is planted first on the caller's
# PATH, and a sudo stand-in (the library's AH_SUDO_BIN, standing in for the
# root-owned sudo ah_resolve_sudo finds) looks its command up on that PATH, as
# sudo does where sudoers sets no secure_path. A planted tool that runs
# records itself.
#
# 1. ah_root_write and ah_sudo: the sudo stand-in, never the planted sudo, is
#    handed /bin/sh by its absolute path, no planted tool runs, the file gets
#    its content and mode. Any user.
# 2. ah_install_root_owned_tree into a prefix in a temporary directory: the
#    copies hold their sources' content with the given modes, SHA256SUMS
#    lists them, directories are 0755, no planted tool runs.
# 3. A copy that changes before root's verification: the install fails and
#    its directory is removed.
# 4. ah_install_sudoers_drop_in into a temporary sudoers.d: a valid fragment
#    is installed 0440 after visudo accepts it; an invalid one is refused and
#    leaves nothing behind. Skipped without visudo.
# 5. ah_uninstall_root_owned: refuses an install directory that is not
#    directly under the prefix, or is a symlink (its target kept); removes
#    the drop-in, the directory and the then-empty prefix.
# 6. (F6) ah_resolve_sudo: with a planted sudo first on PATH it prints a
#    sudo from AH_SUDO_CANDIDATE_DIRS, never the planted one, and a candidate
#    directory the developer owns is refused. Any user.
# 7. (F5) ah_root_path with a world-writable candidate directory that holds a
#    planted `stat` printing "0 755" (and a `readlink`): the directory is left
#    out, and the ownership checks use a stat from AH_TRUSTED_TOOL_DIRS. Any
#    user.
# 8. ah_uninstall_all_root_owned (`disable --all`): removes every drop-in and
#    install directory of one kind, a drop-in without a directory and a
#    directory without a drop-in included, lists them, and keeps the other
#    kind and unrelated drop-ins; a symlinked install directory of the kind is
#    refused and its target kept.
# Cases 2-5 and 8 need root, since the ownership checks want root-owned files;
# skipped otherwise, which the log says. Nothing outside the temporary
# directory is written: the prefix and the sudoers directory are redirected
# there, and the sudo stand-in runs commands with the test's own privileges.
#
# Falsifying mutations: replace ah_sudo's `"$sudo_bin"` with a bare `sudo` and
# case 1 fails (the planted sudo runs); make ah_resolve_sudo print
# `command -v sudo`, or drop its ah_root_owned_file_ok check, and case 6
# fails; restore `PATH="$AH_ROOT_PATH_CANDIDATES" stat` in ah_stat_uid_mode
# and case 7 fails (the planted stat vouches for its own directory); make
# ah_uninstall_all_root_owned skip AH_ROOT_INSTALL_PREFIX and case 8 fails
# (the directory without a drop-in stays).

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
LOG_FILE="$LOG_DIR/root-owned-install-$$-$(date +%s%N).log"
mkdir -p "$LOG_DIR"
: >"$LOG_FILE"

fail() {
  echo "FAIL: $*" >>"$LOG_FILE"
  echo "FAIL: $* (log: $LOG_FILE, $(wc -c <"$LOG_FILE") bytes)" >&2
  exit 1
}

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/root-owned-install.XXXXXX")"
trap 'rm -rf "$TMP_ROOT"' EXIT
REAL_PATH="$PATH"
SUDO_LOG="$TMP_ROOT/sudo.log"
PLANTED_LOG="$TMP_ROOT/planted.log"
mkdir -p "$TMP_ROOT/stubs" "$TMP_ROOT/planted"
: >"$SUDO_LOG"
: >"$PLANTED_LOG"

for tool in sudo sh install visudo mkdir mv rm test find chmod cat rmdir xargs; do
  printf '#!/bin/sh\necho "%s $*" >>"%s"\nexit 1\n' "$tool" "$PLANTED_LOG" >"$TMP_ROOT/planted/$tool"
  chmod 0755 "$TMP_ROOT/planted/$tool"
done
cat >"$TMP_ROOT/stubs/sudo" <<'EOF'
#!/usr/bin/env bash
printf '%q ' "$@" >>"$AH_TEST_SUDO_LOG"
echo >>"$AH_TEST_SUDO_LOG"
# Case 3: change an installed copy just before root's verification.
if [ -n "${AH_TEST_TAMPER:-}" ] && [[ "$*" == *sha256sum* ]]; then
  echo tampered >>"$AH_TEST_TAMPER"
fi
[ "${1:-}" = "--" ] && shift
exec "$@"
EOF
chmod 0755 "$TMP_ROOT/stubs/sudo"

# shellcheck source=../lib/root-owned-install.sh
source "$REPO_ROOT/scripts/lib/root-owned-install.sh"
PREFIX="$TMP_ROOT/prefix"
# Read by the library's functions.
# shellcheck disable=SC2034
AH_ROOT_INSTALL_PREFIX="$PREFIX"
# The sudo ah_sudo runs: the stand-in, set after sourcing as the library
# expects (it never takes AH_SUDO_BIN from the environment).
# shellcheck disable=SC2034
AH_SUDO_BIN="$TMP_ROOT/stubs/sudo"

# lib_call FUNCTION [ARG...]: run a library function the way the installers
# do (errexit on), with the planted tools and the sudo stand-in first on PATH.
# Sets RC.
lib_call() {
  set +e
  (
    set -euo pipefail
    PATH="$TMP_ROOT/planted:$REAL_PATH"
    export AH_TEST_SUDO_LOG="$SUDO_LOG"
    "$@"
  ) >>"$LOG_FILE" 2>&1
  RC=$?
  set -e
  echo "$1: rc=$RC" >>"$LOG_FILE"
}

no_planted_tool_ran() {
  [ ! -s "$PLANTED_LOG" ] || fail "$1: a root step ran a tool from the caller's PATH: $(head -3 "$PLANTED_LOG")"
}
sudo_ran_bin_sh_only() {
  local line
  [ -s "$SUDO_LOG" ] || fail "$1: never reached sudo"
  while IFS= read -r line; do
    case "$line" in
    "-- /bin/sh -c "*) ;;
    *) fail "$1: sudo was handed something other than /bin/sh by its absolute path: ${line:0:100}" ;;
    esac
  done <"$SUDO_LOG"
}
mode_of() {
  stat -c %a -- "$1" 2>/dev/null || stat -f %Lp -- "$1"
}

# ── 1. ah_root_write and ah_sudo ─────────────────────────────────────────────
mkdir -p "$TMP_ROOT/case1"
printf 'payload\n' >"$TMP_ROOT/case1.src"
lib_call ah_root_write "$TMP_ROOT/case1/file" 0640 <"$TMP_ROOT/case1.src"
no_planted_tool_ran "case 1 (ah_root_write)"
sudo_ran_bin_sh_only "case 1 (ah_root_write)"
[ "$RC" -eq 0 ] || fail "case 1: ah_root_write failed (rc=$RC)"
cmp -s "$TMP_ROOT/case1.src" "$TMP_ROOT/case1/file" || fail "case 1: ah_root_write wrote something else"
[ "$(mode_of "$TMP_ROOT/case1/file")" = 640 ] || fail "case 1: mode $(mode_of "$TMP_ROOT/case1/file"), not 640"
lib_call ah_sudo mkdir -p -- "$TMP_ROOT/case1/dir"
no_planted_tool_ran "case 1 (ah_sudo)"
sudo_ran_bin_sh_only "case 1 (ah_sudo)"
[ "$RC" -eq 0 ] && [ -d "$TMP_ROOT/case1/dir" ] || fail "case 1: ah_sudo mkdir failed (rc=$RC)"
echo "case 1 ok" >>"$LOG_FILE"

# ── 6. sudo by an absolute, root-owned path ──────────────────────────────────
resolved="$(PATH="$TMP_ROOT/planted:$REAL_PATH" ah_resolve_sudo 2>>"$LOG_FILE" || true)"
echo "case 6: ah_resolve_sudo -> '$resolved'" >>"$LOG_FILE"
[ "$resolved" != "$TMP_ROOT/planted/sudo" ] || fail "case 6: ah_resolve_sudo chose the sudo planted on the caller's PATH"
if [ -n "$resolved" ]; then
  case " $AH_SUDO_CANDIDATE_DIRS " in
  *" ${resolved%/sudo} "*) ;;
  *) fail "case 6: ah_resolve_sudo chose $resolved, outside $AH_SUDO_CANDIDATE_DIRS" ;;
  esac
fi
mkdir -p "$TMP_ROOT/devbin"
cp "$TMP_ROOT/planted/sudo" "$TMP_ROOT/devbin/sudo"
[ "$(id -u)" != "0" ] || chown -R 65534:65534 "$TMP_ROOT/devbin"
if (AH_SUDO_CANDIDATE_DIRS="$TMP_ROOT/devbin" && ah_resolve_sudo) >>"$LOG_FILE" 2>&1; then
  fail "case 6: ah_resolve_sudo accepted a sudo in a directory the developer owns"
fi
no_planted_tool_ran "case 6"
echo "case 6 ok" >>"$LOG_FILE"

# ── 7. a planted stat in a writable candidate directory ──────────────────────
WRITABLE="$TMP_ROOT/writable-bin"
mkdir -p "$WRITABLE"
printf '#!/bin/sh
echo "stat $*" >>"%s"
echo "0 755"
' "$PLANTED_LOG" >"$WRITABLE/stat"
printf '#!/bin/sh
echo "readlink $*" >>"%s"
exit 1
' "$PLANTED_LOG" >"$WRITABLE/readlink"
chmod 0755 "$WRITABLE/stat" "$WRITABLE/readlink"
chmod 0777 "$WRITABLE"
[ "$(id -u)" != "0" ] || chown -R 65534:65534 "$WRITABLE"
root_path="$(
  # Read by ah_root_path.
  # shellcheck disable=SC2034
  AH_ROOT_PATH_CANDIDATES="$WRITABLE:/usr/bin:/bin"
  AH_STAT_BIN=""
  ah_root_path
)"
echo "case 7: ah_root_path -> '$root_path'" >>"$LOG_FILE"
case ":$root_path:" in
*":$WRITABLE:"*) fail "case 7: the world-writable $WRITABLE vouched for itself and joined the root PATH ($root_path)" ;;
esac
no_planted_tool_ran "case 7"
(
  AH_STAT_BIN=""
  ah_trusted_tools_init || exit 0
  case " $AH_TRUSTED_TOOL_DIRS " in
  *" ${AH_STAT_BIN%/stat} "*) ;;
  *) exit 1 ;;
  esac
) || fail "case 7: the ownership checks use a stat outside $AH_TRUSTED_TOOL_DIRS"
echo "case 7 ok" >>"$LOG_FILE"

if [ "$(id -u)" != "0" ] || ! ah_root_owned_dir_chain_ok "$TMP_ROOT"; then
  echo "cases 2-5 and 8 skipped: need root and a root-owned temporary directory" >>"$LOG_FILE"
  echo PASS >>"$LOG_FILE"
  exit 0
fi

# ── 2. install a tree ────────────────────────────────────────────────────────
SRC="$TMP_ROOT/src"
mkdir -p "$SRC"
printf 'echo sourced\n' >"$SRC/a.sh"
printf 'binary\n' >"$SRC/tool"
# Read through var: by ah_install_root_owned_tree.
# shellcheck disable=SC2034
WRAPPER_TEXT='#!/bin/sh
echo wrapper'
INSTALL="$PREFIX/iteration-x"
: >"$SUDO_LOG"
lib_call ah_install_root_owned_tree "$INSTALL" \
  "scripts/a.sh|0644|$SRC/a.sh" "target/release/tool|0755|$SRC/tool" "wrapper|0755|var:WRAPPER_TEXT"
no_planted_tool_ran "case 2"
sudo_ran_bin_sh_only "case 2"
[ "$RC" -eq 0 ] || fail "case 2: ah_install_root_owned_tree failed (rc=$RC)"
for copy in scripts/a.sh:a.sh target/release/tool:tool; do
  cmp -s "$SRC/${copy#*:}" "$INSTALL/${copy%%:*}" || fail "case 2: $INSTALL/${copy%%:*} differs from its source"
done
[ "$(cat "$INSTALL/wrapper")" = "$WRAPPER_TEXT" ] || fail "case 2: the generated wrapper differs"
for check in "scripts/a.sh 644" "target/release/tool 755" "wrapper 755" "SHA256SUMS 444" \
  ". 755" "scripts 755" "target 755" "target/release 755"; do
  path="$INSTALL/${check% *}"
  [ "$(mode_of "$path")" = "${check#* }" ] || fail "case 2: $path has mode $(mode_of "$path"), not ${check#* }"
done
(cd "$INSTALL" && sha256sum -c --quiet SHA256SUMS) >>"$LOG_FILE" 2>&1 || fail "case 2: SHA256SUMS does not match"
[ "$(wc -l <"$INSTALL/SHA256SUMS")" -eq 3 ] || fail "case 2: SHA256SUMS does not list the three copies"
echo "case 2 ok" >>"$LOG_FILE"

# ── 3. a copy that changes before root's verification ────────────────────────
export AH_TEST_TAMPER="$PREFIX/iteration-y/scripts/a.sh"
lib_call ah_install_root_owned_tree "$PREFIX/iteration-y" "scripts/a.sh|0644|$SRC/a.sh"
unset AH_TEST_TAMPER
[ "$RC" -ne 0 ] || fail "case 3: accepted a copy that changed before the verification"
[ ! -e "$PREFIX/iteration-y" ] || fail "case 3: left $PREFIX/iteration-y behind"
echo "case 3 ok" >>"$LOG_FILE"

# ── 4. a sudoers drop-in ─────────────────────────────────────────────────────
SUDOERS_D="$TMP_ROOT/sudoers.d"
DROP_IN="$SUDOERS_D/ah-test"
if PATH="$(ah_root_path)" command -v visudo >/dev/null 2>&1; then
  TEXT="Cmnd_Alias AH_TEST = $INSTALL/wrapper start
nobody ALL=(root) NOPASSWD: AH_TEST"
  : >"$SUDO_LOG"
  lib_call ah_install_sudoers_drop_in "$DROP_IN" "$TEXT"
  no_planted_tool_ran "case 4"
  sudo_ran_bin_sh_only "case 4"
  [ "$RC" -eq 0 ] || fail "case 4: a valid fragment was refused (rc=$RC)"
  [ "$(cat "$DROP_IN")" = "$TEXT" ] && [ "$(mode_of "$DROP_IN")" = 440 ] ||
    fail "case 4: the drop-in differs or has mode $(mode_of "$DROP_IN")"
  lib_call ah_install_sudoers_drop_in "$SUDOERS_D/ah-bad" "this is = not sudoers ("
  [ "$RC" -ne 0 ] || fail "case 4: an invalid fragment was installed"
  [ ! -e "$SUDOERS_D/ah-bad" ] && [ ! -e "$SUDOERS_D/.ah-bad.new" ] ||
    fail "case 4: an invalid fragment left a file behind"
  echo "case 4 ok" >>"$LOG_FILE"
else
  echo "case 4 skipped: no visudo on the root PATH" >>"$LOG_FILE"
fi

# ── 5. uninstall ─────────────────────────────────────────────────────────────
for bad in "$PREFIX/iteration-x/scripts" "$TMP_ROOT/src" "$PREFIX/"; do
  lib_call ah_uninstall_root_owned "$DROP_IN" "$bad"
  [ "$RC" -ne 0 ] || fail "case 5: accepted $bad as an install directory"
  [ -e "$bad" ] || fail "case 5: removed $bad"
done
mkdir -p "$TMP_ROOT/victim"
echo keep >"$TMP_ROOT/victim/file"
ln -s "$TMP_ROOT/victim" "$PREFIX/iteration-link"
lib_call ah_uninstall_root_owned "$SUDOERS_D/ah-none" "$PREFIX/iteration-link"
[ "$RC" -ne 0 ] || fail "case 5: accepted a symlinked install directory"
[ -f "$TMP_ROOT/victim/file" ] || fail "case 5: removed the target of a symlinked install directory"
rm -f "$PREFIX/iteration-link"
: >"$SUDO_LOG"
lib_call ah_uninstall_root_owned "$DROP_IN" "$INSTALL"
no_planted_tool_ran "case 5"
sudo_ran_bin_sh_only "case 5"
[ "$RC" -eq 0 ] || fail "case 5: uninstall failed (rc=$RC)"
[ ! -e "$DROP_IN" ] && [ ! -e "$INSTALL" ] && [ ! -e "$PREFIX" ] ||
  fail "case 5: left the drop-in, the install directory or the empty prefix behind"
echo "case 5 ok" >>"$LOG_FILE"

# ── 8. every drop-in and install directory of one kind ───────────────────────
# Read by the library's functions.
# shellcheck disable=SC2034
AH_SUDOERS_DIR="$SUDOERS_D"
mkdir -p "$SUDOERS_D" "$PREFIX/iteration-a/scripts" "$PREFIX/iteration-orphan" "$PREFIX/bpf-debug-a"
echo copy >"$PREFIX/iteration-a/scripts/start.sh"
for name in ah-agent-iteration-a ah-agent-iteration-nodir ah-bpf-debug-a zz-other; do
  echo "# $name" >"$SUDOERS_D/$name"
done
: >"$SUDO_LOG"
lib_call ah_uninstall_all_root_owned ah-agent-iteration- iteration-
no_planted_tool_ran "case 8"
sudo_ran_bin_sh_only "case 8"
[ "$RC" -eq 0 ] || fail "case 8: removing every drop-in of a kind failed (rc=$RC)"
for gone in "$SUDOERS_D/ah-agent-iteration-a" "$SUDOERS_D/ah-agent-iteration-nodir" \
  "$PREFIX/iteration-a" "$PREFIX/iteration-orphan"; do
  [ ! -e "$gone" ] || fail "case 8: $gone was not removed"
  grep -qxF "Removed: $gone" "$LOG_FILE" || fail "case 8: the removal of $gone was not listed"
done
for kept in "$SUDOERS_D/ah-bpf-debug-a" "$SUDOERS_D/zz-other" "$PREFIX/bpf-debug-a"; do
  [ -e "$kept" ] || fail "case 8: $kept, not of the kind removed, was removed"
done
ln -s "$TMP_ROOT/victim" "$PREFIX/iteration-link"
lib_call ah_uninstall_all_root_owned ah-agent-iteration- iteration-
[ "$RC" -ne 0 ] || fail "case 8: accepted a symlinked install directory"
[ -f "$TMP_ROOT/victim/file" ] || fail "case 8: removed the target of a symlinked install directory"
echo "case 8 ok" >>"$LOG_FILE"

echo PASS >>"$LOG_FILE"
