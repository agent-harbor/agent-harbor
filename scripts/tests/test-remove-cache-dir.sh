#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# ah_remove_cache_dir (scripts/lib/remove-cache-dir.sh), which
# cleanup-test-filesystems.sh uses to remove $HOME/.cache/agent-harbor when
# root-owned leftovers stop a plain removal, must never let the root removal
# follow a symlink that a process running as the developer planted:
#
# 1. $HOME/.cache is a symlink to a directory with an `agent-harbor` of its
#    own (the "victim"): refused, the victim kept, no sudo.
# 2. $HOME/.cache is swapped for such a symlink while sudo waits for the
#    password (the sudo stand-in swaps it before running the command): the
#    root side refuses and the victim is kept.
# 3. The cache directory is a symlink to a victim: refused, no sudo.
# 4. Paths other than $HOME/.cache/<name>: refused, no sudo.
# 5. An ordinary cache directory: removed through sudo, which runs /bin/sh
#    (an absolute path) on the physical $HOME/.cache.
# 6. The cache directory is swapped for a symlink to a victim while sudo
#    waits: the victim is kept.
# 7. Called as root, as under an automation wrapper's sudo with the
#    developer's $HOME: cases 5 and 1 again, without sudo. Needs root;
#    skipped otherwise, which the log says.
# 8. (F6) In cases 5 and 6 a `sudo` planted first on the caller's PATH never
#    runs: the removal runs the library's AH_SUDO_BIN (here the stand-in,
#    standing in for the root-owned sudo ah_resolve_sudo finds). Replace
#    `"$sudo_bin"` with a bare `sudo` in ah_remove_cache_dir and case 5 fails.
#
# Cases 1-6 run as the developer: uid 65534 through setpriv when the test runs
# as root, else the current user. A stand-in `rm` makes the removal as the
# developer fail, as root-owned leftovers do, and the sudo stand-in runs the
# command it is given without any privilege (and without the stand-in `rm`),
# so everything stays in a temporary directory. Restore the old lexical guard
# (`case "$CACHE_DIR" in "$HOME"/.cache/?*)` then `sudo rm -rf "$CACHE_DIR"`)
# and case 1 fails.

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
LOG_FILE="$LOG_DIR/remove-cache-dir-$$-$(date +%s%N).log"
mkdir -p "$LOG_DIR"
: >"$LOG_FILE"

fail() {
  echo "FAIL: $*" >>"$LOG_FILE"
  echo "FAIL: $* (log: $LOG_FILE, $(wc -c <"$LOG_FILE") bytes)" >&2
  exit 1
}

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/remove-cache-dir.XXXXXX")"
trap 'rm -rf "$TMP_ROOT"' EXIT
REAL_PATH="$PATH"
SUDO_LOG="$TMP_ROOT/sudo.log"

# The libraries, where the unprivileged developer can read them.
mkdir -p "$TMP_ROOT/lib" "$TMP_ROOT/stubs" "$TMP_ROOT/trusted"
PLANTED_LOG="$TMP_ROOT/planted.log"
cp "$REPO_ROOT/scripts/lib/remove-cache-dir.sh" "$REPO_ROOT/scripts/lib/root-owned-install.sh" "$TMP_ROOT/lib/"

cat >"$TMP_ROOT/stubs/rm" <<'EOF'
#!/bin/sh
echo "rm: cannot remove: Permission denied (test stand-in)" >&2
exit 1
EOF
# A sudo another process planted on the caller's PATH: records and refuses.
cat >"$TMP_ROOT/stubs/sudo" <<EOF
#!/bin/sh
echo "planted sudo \$*" >>"$PLANTED_LOG"
exit 1
EOF
# The stand-in for the root-owned sudo (AH_SUDO_BIN).
cat >"$TMP_ROOT/trusted/sudo" <<'EOF'
#!/usr/bin/env bash
printf '%q ' "$@" >>"$AH_TEST_SUDO_LOG"
echo >>"$AH_TEST_SUDO_LOG"
if [ -n "${AH_TEST_SWAP_FROM:-}" ]; then
  mv -- "$AH_TEST_SWAP_FROM" "$AH_TEST_SWAP_FROM.moved"
  ln -s -- "$AH_TEST_SWAP_TO" "$AH_TEST_SWAP_FROM"
fi
[ "${1:-}" = "--" ] && shift
PATH="$AH_TEST_REAL_PATH" exec "$@"
EOF
chmod 0755 "$TMP_ROOT/stubs/rm" "$TMP_ROOT/stubs/sudo" "$TMP_ROOT/trusted/sudo"
chmod -R a+rX "$TMP_ROOT/lib"

# What each case runs, in a fresh bash: $1 the library directory, $2 the path.
# AH_SUDO_BIN is set after sourcing, as the library expects (it never takes it
# from the environment).
# shellcheck disable=SC2016 # expanded by that bash
CALL='source "$1/remove-cache-dir.sh" && AH_SUDO_BIN="$AH_TEST_SUDO_BIN" && ah_remove_cache_dir "$2"'

DEVELOPER=()
if [ "$(id -u)" = "0" ]; then
  if ! command -v setpriv >/dev/null 2>&1 || ! setpriv --reuid=65534 --regid=65534 --clear-groups true 2>/dev/null; then
    echo "skip: running as root without a working setpriv to act as the developer" >>"$LOG_FILE"
    exit 0
  fi
  DEVELOPER=(setpriv --reuid=65534 --regid=65534 --clear-groups --)
fi

# new_case NAME: a fresh home with an ordinary cache directory, and a victim
# directory elsewhere that holds an `agent-harbor` with a marker file.
new_case() {
  CASE="$TMP_ROOT/$1"
  HOME_DIR="$CASE/home"
  CACHE="$HOME_DIR/.cache/agent-harbor"
  ELSEWHERE="$CASE/elsewhere"
  mkdir -p "$CACHE/btrfs_mount" "$ELSEWHERE/agent-harbor"
  echo backing >"$CACHE/zfs_backing.img"
  echo keep >"$ELSEWHERE/agent-harbor/marker"
  : >"$SUDO_LOG"
}

# run_as_developer CACHE_DIR [SWAP_FROM SWAP_TO]: ah_remove_cache_dir as the
# developer; sets RC.
run_as_developer() {
  if [ "${#DEVELOPER[@]}" -gt 0 ]; then
    chown -R 65534:65534 "$TMP_ROOT"
  fi
  set +e
  ${DEVELOPER[@]+"${DEVELOPER[@]}"} env HOME="$HOME_DIR" PATH="$TMP_ROOT/stubs:$REAL_PATH" \
    AH_TEST_REAL_PATH="$REAL_PATH" AH_TEST_SUDO_LOG="$SUDO_LOG" AH_TEST_SUDO_BIN="$TMP_ROOT/trusted/sudo" \
    AH_TEST_SWAP_FROM="${2:-}" AH_TEST_SWAP_TO="${3:-}" \
    bash -c "$CALL" bash "$TMP_ROOT/lib" "$1" \
    >>"$LOG_FILE" 2>&1
  RC=$?
  set -e
  echo "rc=$RC sudo: $(cat "$SUDO_LOG")" >>"$LOG_FILE"
}

victim_kept() {
  [ -f "$ELSEWHERE/agent-harbor/marker" ] || fail "$1: the root removal followed a symlink and removed $ELSEWHERE/agent-harbor"
}
no_sudo() {
  [ ! -s "$SUDO_LOG" ] || fail "$1: escalated: $(cat "$SUDO_LOG")"
}

# ── 1. $HOME/.cache is a symlink ─────────────────────────────────────────────
new_case symlinked-cache
mv "$HOME_DIR/.cache" "$HOME_DIR/.cache.real"
ln -s "$ELSEWHERE" "$HOME_DIR/.cache"
run_as_developer "$CACHE"
victim_kept "case 1"
[ "$RC" -ne 0 ] || fail "case 1: reported success for a symlinked \$HOME/.cache"
no_sudo "case 1"
echo "case 1 ok" >>"$LOG_FILE"

# ── 2. $HOME/.cache swapped for a symlink while sudo waits ───────────────────
new_case swap-cache
run_as_developer "$CACHE" "$HOME_DIR/.cache" "$ELSEWHERE"
victim_kept "case 2"
[ "$RC" -ne 0 ] || fail "case 2: reported success after \$HOME/.cache was swapped"
[ -s "$SUDO_LOG" ] || fail "case 2: never reached sudo, so the swap was not exercised"
echo "case 2 ok" >>"$LOG_FILE"

# ── 3. the cache directory is a symlink ──────────────────────────────────────
new_case symlinked-cache-dir
rm -rf "$CACHE"
ln -s "$ELSEWHERE/agent-harbor" "$CACHE"
run_as_developer "$CACHE"
victim_kept "case 3"
[ "$RC" -ne 0 ] || fail "case 3: reported success for a symlinked cache directory"
no_sudo "case 3"
echo "case 3 ok" >>"$LOG_FILE"

# ── 4. paths other than $HOME/.cache/<name> ──────────────────────────────────
new_case outside
mkdir -p "$HOME_DIR/.cache/a/b"
for path in "$HOME_DIR/.cache/a/b" "$ELSEWHERE/agent-harbor" "$HOME_DIR/.cache/.." "$HOME_DIR/.cache/"; do
  run_as_developer "$path"
  [ "$RC" -ne 0 ] || fail "case 4: accepted $path"
  no_sudo "case 4 ($path)"
done
victim_kept "case 4"
[ -d "$HOME_DIR/.cache/a/b" ] || fail "case 4: removed $HOME_DIR/.cache/a/b"
echo "case 4 ok" >>"$LOG_FILE"

# ── 5. an ordinary cache directory ───────────────────────────────────────────
new_case ordinary
run_as_developer "$CACHE"
[ "$RC" -eq 0 ] || fail "case 5: failed to remove an ordinary cache directory (rc=$RC)"
[ ! -e "$CACHE" ] || fail "case 5: $CACHE is still there"
[ "$(wc -l <"$SUDO_LOG")" -eq 1 ] || fail "case 5: expected one sudo call, got: $(cat "$SUDO_LOG")"
read -r -a sudo_args <"$SUDO_LOG"
[ "${sudo_args[0]}" = "--" ] && [ "${sudo_args[1]}" = "/bin/sh" ] ||
  fail "case 5: sudo ran '${sudo_args[*]:0:2}', not /bin/sh by its absolute path"
physical_cache="$(cd -P "$HOME_DIR/.cache" && pwd -P)"
# The script itself may span several words; its arguments are the last three.
n="${#sudo_args[@]}"
[ "${sudo_args[n - 3]}" = "$physical_cache" ] && [ "${sudo_args[n - 2]}" = agent-harbor ] ||
  fail "case 5: sudo was not handed the physical \$HOME/.cache and the entry's name: ${sudo_args[n - 3]} ${sudo_args[n - 2]}"
echo "case 5 ok" >>"$LOG_FILE"

# ── 6. the cache directory swapped for a symlink while sudo waits ────────────
new_case swap-cache-dir
run_as_developer "$CACHE" "$CACHE" "$ELSEWHERE/agent-harbor"
victim_kept "case 6"
[ -s "$SUDO_LOG" ] || fail "case 6: never reached sudo, so the swap was not exercised"
echo "case 6 ok" >>"$LOG_FILE"

# ── 7. called as root ────────────────────────────────────────────────────────
if [ "$(id -u)" = "0" ]; then
  run_as_root() {
    set +e
    env HOME="$HOME_DIR" PATH="$TMP_ROOT/stubs:$REAL_PATH" AH_TEST_REAL_PATH="$REAL_PATH" AH_TEST_SUDO_LOG="$SUDO_LOG" \
      AH_TEST_SUDO_BIN="$TMP_ROOT/trusted/sudo" bash -c "$CALL" bash "$TMP_ROOT/lib" "$1" >>"$LOG_FILE" 2>&1
    RC=$?
    set -e
  }
  new_case root-ordinary
  run_as_root "$CACHE"
  [ "$RC" -eq 0 ] && [ ! -e "$CACHE" ] || fail "case 7: root failed to remove an ordinary cache directory (rc=$RC)"
  no_sudo "case 7"
  new_case root-symlinked-cache
  mv "$HOME_DIR/.cache" "$HOME_DIR/.cache.real"
  ln -s "$ELSEWHERE" "$HOME_DIR/.cache"
  run_as_root "$CACHE"
  victim_kept "case 7"
  [ "$RC" -ne 0 ] || fail "case 7: root reported success for a symlinked \$HOME/.cache"
  no_sudo "case 7"
  echo "case 7 ok" >>"$LOG_FILE"
else
  echo "case 7 skipped: needs root" >>"$LOG_FILE"
fi

[ ! -s "$PLANTED_LOG" ] || fail "case 8: the sudo planted on the caller's PATH ran: $(cat "$PLANTED_LOG")"
echo "case 8 ok" >>"$LOG_FILE"
echo PASS >>"$LOG_FILE"
