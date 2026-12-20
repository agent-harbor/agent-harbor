#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# What scripts/manage-agent-iteration-sudoers.sh and
# scripts/manage-bpf-debug-sudoers.sh do before and around their root steps,
# run as separate processes the way the Just recipes run them.
#
# 1. A checkout whose path holds a newline followed by a sudoers rule
#    (`<user> ALL=(ALL) NOPASSWD: ALL`): `render` of either installer refuses
#    it and prints no such rule, and `enable` stops before any root step.
#    Mutation: drop the ah_sudoers_comment_text_ok call from render_drop_in;
#    `render` then prints the planted rule on a line of its own.
# 2. A checkout whose path holds a backslash (no control character, but a
#    line scripts/check_sudoers_dropins.py refuses): `enable` stops before any
#    root step and gives the checker's reason.
#    Mutation: drop the ah_check_drop_in_text call from enable; the sudo
#    stand-in is then called.
# 3. With no daemonctl built, `disable <id>` removes exactly that worktree's
#    drop-in, `disable --all` every drop-in of its kind and nothing else, and
#    an argument that is not a workspace identifier (`../x`, `ALL`, `-x`) is
#    refused before any root step.
#    Mutation: call use_this_worktree first in disable (daemonctl looked up
#    for every action, as before); `disable <id>` then fails.
# 4. Drop-ins an earlier version of the installers wrote (checkout scripts
#    with env_keep; perf, bpftrace, cat and ls with open arguments) are
#    reported after `disable`, each with the command that removes it; a
#    current drop-in is not, and once they are removed nothing is reported.
#    Mutation: make ah_warn_stale_drop_ins return 0 before its loop.
# 5. The wrappers `enable` installs run their root-owned copies with nothing
#    from the caller's environment but the identity sudo sets: run with a
#    planted AH_TEST_INJECTED and AGENTHARBORFS_FUSE_ALLOW_OTHER (as a host
#    whose sudoers keeps the environment would pass them on), the start and
#    stop scripts (for `start`, `stop` and `restart`) and the kprobe helper
#    see neither, and see the wrapper's PATH and pinned paths.
#    Mutation: drop `"$ROOT_ENV" -i "${RUN_ENV[@]}"` from the wrapper's
#    `start` line (or `-i` from the BPF wrapper's exec); the planted variables
#    then reach the script.
# 6. The BPF drop-in's comment says what the grant still discloses: kernel
#    addresses, the system-wide trace buffer, other kprobes, the kernel log.
#    Mutation: drop one of those comment lines from render_drop_in. (Quoting
#    a subcommand there with backticks, which the unquoted heredoc runs,
#    fails case 4 first: the shell's error lands in the rendered drop-in.)
#
# Root steps go to a sudo stand-in (AH_TEST_SUDO_STUB) that records them and
# runs them with the test's own privileges, with /etc/sudoers.d and the
# install prefix mapped into a temporary directory: nothing outside that
# directory is written. The installers accept the stand-in only in an
# unprivileged process (ah_test_sudo_stub_ok), so run as root this test runs
# them as uid 65534 (setpriv; skipped without it). Needs python3 (the
# checker) and visudo (skipped without them, which the log says).

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
LOG_FILE="$LOG_DIR/sudoers-installers-$$-$(date +%s%N).log"
mkdir -p "$LOG_DIR"
: >"$LOG_FILE"

fail() {
  echo "FAIL: $*" >>"$LOG_FILE"
  echo "FAIL: $* (log: $LOG_FILE, $(wc -c <"$LOG_FILE") bytes)" >&2
  exit 1
}
skip() {
  echo "skip: $*" >>"$LOG_FILE"
  exit 0
}

PYTHON="$(command -v python3)" || skip "needs python3 (scripts/check_sudoers_dropins.py)"
VISUDO="$(command -v visudo || true)"
for candidate in /usr/sbin/visudo /sbin/visudo; do
  if [ -z "$VISUDO" ] && [ -x "$candidate" ]; then
    VISUDO="$candidate"
  fi
done
[ -n "$VISUDO" ] || skip "needs visudo (the installers check the rendered drop-in with it)"

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/sudoers-installers.XXXXXX")"
trap 'rm -rf "$TMP_ROOT"' EXIT
chmod 0755 "$TMP_ROOT"
# The installers accept the sudo stand-in only from a real directory.
TMP_ROOT="$(cd -P "$TMP_ROOT" && pwd -P)"

# The account the installers run as: ours, or uid 65534 when we are root.
if [ "$(id -u)" = "0" ]; then
  if ! command -v setpriv >/dev/null 2>&1 || ! setpriv --reuid=65534 --regid=65534 --clear-groups true 2>/dev/null; then
    skip "run as root, and setpriv cannot run the installers as uid 65534"
  fi
  as_user() { setpriv --reuid=65534 --regid=65534 --clear-groups -- "$@"; }
  USER_PATH="$(dirname "$PYTHON"):$(dirname "$VISUDO"):/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
else
  as_user() { "$@"; }
  USER_PATH="$(dirname "$PYTHON"):$(dirname "$VISUDO"):$PATH"
fi

FAKE="$TMP_ROOT/fake"
SUDOERS="$FAKE/etc/sudoers.d"
mkdir -p "$SUDOERS" "$TMP_ROOT/home"
SUDO_LOG="$TMP_ROOT/sudo.log"
: >"$SUDO_LOG"

# The sudo stand-in: records each root step, then runs it with this process's
# own privileges, with the root-only directories mapped into $FAKE.
cat >"$TMP_ROOT/sudo-stub" <<'EOF'
#!/usr/bin/env bash
printf '%q ' "$@" >>"$AH_TEST_SUDO_LOG"
echo >>"$AH_TEST_SUDO_LOG"
[ "${1:-}" = "--" ] && shift
args=()
for arg in "$@"; do
  case "$arg" in
  /etc/sudoers.d | /etc/sudoers.d/* | /usr/local/libexec/agent-harbor | /usr/local/libexec/agent-harbor/*)
    arg="$AH_TEST_FAKE_ROOT$arg"
    ;;
  esac
  args+=("$arg")
done
exec "${args[@]}"
EOF
chmod 0755 "$TMP_ROOT/sudo-stub"

# Build output: a daemonctl stand-in printing this worktree's paths for the
# workspace identifier in AH_TEST_WORKSPACE_ID, and the binaries `enable` copies.
TARGET="$TMP_ROOT/target"
mkdir -p "$TARGET/release" "$TMP_ROOT/no-target"
cat >"$TARGET/release/ah-fs-snapshots-daemonctl" <<'EOF'
#!/bin/sh
case "$1" in
print-socket-path) echo "/run/user/1000/agentharborfsd/$AH_TEST_WORKSPACE_ID/ah-fs-snapshots-daemon" ;;
print-fuse-runtime-dir) echo "/run/user/1000/agentharborfs-fuse-$AH_TEST_WORKSPACE_ID" ;;
print-log-dir) echo "/var/log/ah-test-$AH_TEST_WORKSPACE_ID" ;;
print-mount-point) echo "/run/user/1000/agentharborfs-$AH_TEST_WORKSPACE_ID" ;;
*) exit 1 ;;
esac
EOF
for bin in ah-fs-snapshots-daemon agentharborfs-fuse-host; do
  printf '#!/bin/sh\nexit 0\n' >"$TARGET/release/$bin"
done
chmod 0755 "$TARGET"/release/*

# make_checkout DIR: a copy, at DIR, of the files the installers read.
make_checkout() {
  local dir="$1" f
  mkdir -p "$dir/scripts/lib"
  for f in manage-agent-iteration-sudoers.sh manage-bpf-debug-sudoers.sh check_sudoers_dropins.py \
    ah-tracefs-kprobe.sh start-ah-fs-snapshots-daemon.sh stop-ah-fs-snapshots-daemon.sh test-filesystems-config.sh; do
    cp "$REPO_ROOT/scripts/$f" "$dir/scripts/$f"
  done
  cp "$REPO_ROOT"/scripts/lib/*.sh "$dir/scripts/lib/"
}

# run_installer CHECKOUT SCRIPT ARG...: run CHECKOUT/scripts/SCRIPT as the
# test's account with the sudo stand-in. Uses AH_TEST_TARGET (default: the
# build output above) and AH_TEST_WORKSPACE_ID (default: test-1a2b3c4d).
# Sets RC, OUT (the output's file) and SUDO_CALLS (how many root steps ran).
RUNS=0
run_installer() {
  local checkout="$1" script="$2"
  shift 2
  RUNS=$((RUNS + 1))
  OUT="$TMP_ROOT/out.$RUNS"
  : >"$SUDO_LOG"
  set +e
  as_user env -i PATH="$USER_PATH" HOME="$TMP_ROOT/home" \
    CARGO_TARGET_DIR="${AH_TEST_TARGET:-$TARGET}" \
    AH_TEST_WORKSPACE_ID="${AH_TEST_WORKSPACE_ID:-test-1a2b3c4d}" \
    AH_TEST_TMP_ROOT="$TMP_ROOT" AH_TEST_SUDO_STUB="$TMP_ROOT/sudo-stub" \
    AH_TEST_SUDO_LOG="$SUDO_LOG" AH_TEST_FAKE_ROOT="$FAKE" \
    timeout 120 bash "$checkout/scripts/$script" "$@" >"$OUT" 2>&1
  RC=$?
  set -e
  SUDO_CALLS="$(grep -c . "$SUDO_LOG" || true)"
  {
    printf -- '--- %s %s (rc=%s, %s root steps)\n' "$script" "$*" "$RC" "$SUDO_CALLS"
    cat "$OUT"
  } >>"$LOG_FILE"
}

BOTH=(manage-agent-iteration-sudoers.sh manage-bpf-debug-sudoers.sh)

# ── 1. a newline in the checkout path ────────────────────────────────────────
NL_CHECKOUT="$TMP_ROOT/co"$'\n'"nobody ALL=(ALL) NOPASSWD: ALL"$'\n'"#"
make_checkout "$NL_CHECKOUT"
[ "$(id -u)" != "0" ] || chown -R 65534:65534 "$TMP_ROOT"
for script in "${BOTH[@]}"; do
  run_installer "$NL_CHECKOUT" "$script" render
  ! grep -qx 'nobody ALL=(ALL) NOPASSWD: ALL' "$OUT" ||
    fail "case 1: $script render printed the rule planted in the checkout path"
  [ "$RC" -ne 0 ] || fail "case 1: $script render accepted a checkout path with a newline"
  grep -q 'control character' "$OUT" || fail "case 1: $script render did not say why it refused the checkout path"
  run_installer "$NL_CHECKOUT" "$script" enable
  [ "$RC" -ne 0 ] || fail "case 1: $script enable accepted a checkout path with a newline"
  [ "$SUDO_CALLS" -eq 0 ] || fail "case 1: $script enable ran $SUDO_CALLS root steps for a checkout path with a newline"
  grep -q 'control character' "$OUT" || fail "case 1: $script enable did not say why it refused the checkout path"
done
echo "case 1 ok" >>"$LOG_FILE"

# ── 2. a drop-in the checker refuses ─────────────────────────────────────────
BS_CHECKOUT="$TMP_ROOT/back\\slash"
make_checkout "$BS_CHECKOUT"
[ "$(id -u)" != "0" ] || chown -R 65534:65534 "$TMP_ROOT"
for script in "${BOTH[@]}"; do
  run_installer "$BS_CHECKOUT" "$script" enable
  [ "$SUDO_CALLS" -eq 0 ] || fail "case 2: $script enable ran $SUDO_CALLS root steps for a drop-in the checker refuses"
  [ "$RC" -ne 0 ] || fail "case 2: $script enable succeeded with a drop-in the checker refuses"
  grep -q 'contains a backslash' "$OUT" || fail "case 2: $script enable did not give the checker's reason"
done
echo "case 2 ok" >>"$LOG_FILE"

# ── 3 and 4. disable without a daemon build; stale drop-ins ──────────────────
# Current drop-ins, as `render` prints them, and drop-ins in the forms the
# installers wrote before they named root-owned copies.
run_installer "$REPO_ROOT" manage-agent-iteration-sudoers.sh render
[ "$RC" -eq 0 ] || fail "case 3: render failed (rc=$RC)"
cp "$OUT" "$SUDOERS/ah-agent-iteration-test-1a2b3c4d"
AH_TEST_WORKSPACE_ID=cur-00000004 run_installer "$REPO_ROOT" manage-bpf-debug-sudoers.sh render
[ "$RC" -eq 0 ] || fail "case 3: render failed (rc=$RC)"
cp "$OUT" "$SUDOERS/ah-bpf-debug-cur-00000004"
cat >"$SUDOERS/ah-agent-iteration-old-00000002" <<'EOF'
# Managed by 'just enable-agent-iteration-on-daemon' for worktree:
#     /home/dev/src/agent-harbor
# Workspace identifier: old-00000002
Cmnd_Alias AH_ITER_OLD_00000002 = /home/dev/src/agent-harbor/scripts/start-ah-fs-snapshots-daemon.sh, /home/dev/src/agent-harbor/scripts/stop-ah-fs-snapshots-daemon.sh
Defaults!AH_ITER_OLD_00000002 env_keep += "AH_DEV_MODE AH_DAEMON_LOG_LEVEL AGENTHARBORFS_FUSE_HOSTFS_ROOT"
dev ALL=(root) NOPASSWD: AH_ITER_OLD_00000002
EOF
cat >"$SUDOERS/ah-bpf-debug-old-00000003" <<'EOF'
# Managed by 'just enable-bpf-debug-on-daemon' for worktree:
#     /home/dev/src/agent-harbor
Cmnd_Alias AH_BPF_OLD_00000003 = /usr/bin/bpftrace, /usr/bin/perf, /usr/bin/cat, /usr/bin/ls, /usr/bin/dmesg, /home/dev/src/agent-harbor/scripts/ah-tracefs-kprobe.sh
dev ALL=(root) NOPASSWD: AH_BPF_OLD_00000003
EOF
echo "Defaults !lecture" >"$SUDOERS/zz-unrelated"
[ "$(id -u)" != "0" ] || chown -R 65534:65534 "$TMP_ROOT"
present() { [ -e "$SUDOERS/$1" ] || fail "$2: $SUDOERS/$1 was removed"; }
absent() { [ ! -e "$SUDOERS/$1" ] || fail "$2: $SUDOERS/$1 was not removed"; }
warned() { grep -q "^WARNING: /etc/sudoers.d/$1 is not a drop-in" "$OUT"; }

for arg in ../x ALL -x; do
  AH_TEST_TARGET="$TMP_ROOT/no-target" run_installer "$REPO_ROOT" manage-agent-iteration-sudoers.sh disable "$arg"
  [ "$RC" -ne 0 ] || fail "case 3: disable accepted '$arg' as a workspace identifier"
  [ "$SUDO_CALLS" -eq 0 ] || fail "case 3: disable '$arg' ran $SUDO_CALLS root steps"
done

AH_TEST_TARGET="$TMP_ROOT/no-target" run_installer "$REPO_ROOT" manage-agent-iteration-sudoers.sh disable test-1a2b3c4d
[ "$RC" -eq 0 ] || fail "case 3: disable <id> without a daemon build failed (rc=$RC): $(tail -3 "$OUT")"
absent ah-agent-iteration-test-1a2b3c4d "case 3 (disable <id>)"
for f in ah-agent-iteration-old-00000002 ah-bpf-debug-old-00000003 ah-bpf-debug-cur-00000004 zz-unrelated; do
  present "$f" "case 3 (disable <id>)"
done
grep -qx 'Removed: /etc/sudoers.d/ah-agent-iteration-test-1a2b3c4d' "$OUT" ||
  fail "case 3: disable <id> did not report what it removed"
warned ah-agent-iteration-old-00000002 || fail "case 4: no warning about the earlier iteration drop-in"
warned ah-bpf-debug-old-00000003 || fail "case 4: no warning about the earlier BPF drop-in"
grep -q 'Remove it with: just disable-agent-iteration-on-daemon old-00000002$' "$OUT" ||
  fail "case 4: the warning does not give the command that removes the earlier iteration drop-in"
grep -q 'Remove it with: just disable-bpf-debug-on-daemon old-00000003$' "$OUT" ||
  fail "case 4: the warning does not give the command that removes the earlier BPF drop-in"
! warned ah-bpf-debug-cur-00000004 || fail "case 4: a current BPF drop-in was reported as stale"
echo "case 3 (disable <id>) ok" >>"$LOG_FILE"

AH_TEST_TARGET="$TMP_ROOT/no-target" run_installer "$REPO_ROOT" manage-bpf-debug-sudoers.sh disable --all
[ "$RC" -eq 0 ] || fail "case 3: disable --all failed (rc=$RC): $(tail -3 "$OUT")"
absent ah-bpf-debug-old-00000003 "case 3 (disable --all)"
absent ah-bpf-debug-cur-00000004 "case 3 (disable --all)"
present ah-agent-iteration-old-00000002 "case 3 (BPF disable --all)"
present zz-unrelated "case 3 (disable --all)"
for removed in ah-bpf-debug-old-00000003 ah-bpf-debug-cur-00000004; do
  grep -qx "Removed: /etc/sudoers.d/$removed" "$OUT" || fail "case 3: disable --all did not list the removal of $removed"
done
warned ah-agent-iteration-old-00000002 || fail "case 4: the earlier iteration drop-in is no longer reported"

AH_TEST_TARGET="$TMP_ROOT/no-target" run_installer "$REPO_ROOT" manage-agent-iteration-sudoers.sh disable --all
[ "$RC" -eq 0 ] || fail "case 3: disable --all failed (rc=$RC): $(tail -3 "$OUT")"
absent ah-agent-iteration-old-00000002 "case 3 (disable --all)"
present zz-unrelated "case 3 (disable --all)"
! grep -q 'WARNING' "$OUT" || fail "case 4: a warning remains once every stale drop-in is removed: $(grep WARNING "$OUT" | head -2)"
printf '%s\n' "case 3 (disable --all) ok" "case 4 ok" >>"$LOG_FILE"

# ── 5. the wrappers clear the environment ────────────────────────────────────
# Stand-ins for the installed copies, in a directory standing in for the
# install directory: each records its environment and arguments.
STAGE="$TMP_ROOT/stage"
mkdir -p "$STAGE/scripts"
for copy in scripts/start-ah-fs-snapshots-daemon.sh scripts/stop-ah-fs-snapshots-daemon.sh ah-tracefs-kprobe.sh; do
  name="$(basename "$copy" .sh)"
  printf '#!/bin/sh\nenv >"%s/env.%s"\necho "$*" >"%s/args.%s"\n' "$STAGE" "$name" "$STAGE" "$name" >"$STAGE/$copy"
done
run_installer "$REPO_ROOT" manage-agent-iteration-sudoers.sh render-wrapper
[ "$RC" -eq 0 ] || fail "case 5: render-wrapper failed (rc=$RC)"
sed "s|^INSTALL_DIR=.*|INSTALL_DIR=$STAGE|" "$OUT" >"$STAGE/iteration-wrapper"
WRAPPER_PATH="$(sed -n 's/^PATH=//p' "$OUT")"
run_installer "$REPO_ROOT" manage-bpf-debug-sudoers.sh render-wrapper
[ "$RC" -eq 0 ] || fail "case 5: the BPF installer's render-wrapper failed (rc=$RC)"
sed "s|/usr/local/libexec/agent-harbor/bpf-debug-test-1a2b3c4d/ah-tracefs-kprobe.sh|$STAGE/ah-tracefs-kprobe.sh|" \
  "$OUT" >"$STAGE/bpf-wrapper"
grep -q "$STAGE/ah-tracefs-kprobe.sh" "$STAGE/bpf-wrapper" || fail "case 5: the BPF wrapper does not run the helper by its installed path"
[ "$(id -u)" != "0" ] || chown -R 65534:65534 "$TMP_ROOT"
USER_UID="$(as_user id -u)"

# run_wrapper WRAPPER ARG...: run WRAPPER as sudo would leave it on a host that
# passes the caller's environment on, with two planted variables.
run_wrapper() {
  local wrapper="$1"
  shift
  rm -f "$STAGE"/env.* "$STAGE"/args.*
  set +e
  as_user env -i PATH="$USER_PATH" HOME=/root USER=root LOGNAME=root \
    SUDO_UID="$USER_UID" SUDO_GID="$USER_UID" SUDO_USER=dev \
    AH_TEST_INJECTED=planted AGENTHARBORFS_FUSE_ALLOW_OTHER=1 \
    timeout 60 bash "$STAGE/$wrapper" "$@" >>"$LOG_FILE" 2>&1
  RC=$?
  set -e
  echo "--- $wrapper $* (rc=$RC)" >>"$LOG_FILE"
}
# clean_env NAME WHAT: the stand-in NAME ran, saw neither planted variable, and
# saw the wrapper's PATH.
clean_env() {
  local env_file="$STAGE/env.$1"
  [ -f "$env_file" ] || fail "case 5: $2 did not run $1"
  ! grep -Eq '^(AH_TEST_INJECTED|AGENTHARBORFS_FUSE_ALLOW_OTHER)=' "$env_file" ||
    fail "case 5: $2 passed the caller's variables on to $1: $(grep -E '^(AH_TEST_INJECTED|AGENTHARBORFS_FUSE_ALLOW_OTHER)=' "$env_file" | tr '\n' ' ')"
  grep -qxF "PATH=$WRAPPER_PATH" "$env_file" || fail "case 5: $2 ran $1 with another PATH: $(grep '^PATH=' "$env_file")"
}
for action in start stop restart; do
  run_wrapper iteration-wrapper "$action"
  [ "$RC" -eq 0 ] || fail "case 5: the iteration wrapper's $action failed (rc=$RC)"
  case "$action" in
  start | restart)
    clean_env start-ah-fs-snapshots-daemon "the iteration wrapper's $action"
    grep -qx -- '--no-build' "$STAGE/args.start-ah-fs-snapshots-daemon" || fail "case 5: start ran without --no-build"
    grep -qx 'AH_ITERATION_SOCKET_PATH=/run/user/1000/agentharborfsd/test-1a2b3c4d/ah-fs-snapshots-daemon' \
      "$STAGE/env.start-ah-fs-snapshots-daemon" || fail "case 5: start did not get the pinned socket path"
    grep -qx "SUDO_UID=$USER_UID" "$STAGE/env.start-ah-fs-snapshots-daemon" || fail "case 5: start did not get SUDO_UID"
    ;;
  esac
  case "$action" in
  stop | restart) clean_env stop-ah-fs-snapshots-daemon "the iteration wrapper's $action" ;;
  esac
done
run_wrapper bpf-wrapper list
[ "$RC" -eq 0 ] || fail "case 5: the BPF wrapper failed (rc=$RC)"
clean_env ah-tracefs-kprobe "the BPF wrapper"
[ "$(cat "$STAGE/args.ah-tracefs-kprobe")" = list ] || fail "case 5: the BPF wrapper passed other arguments: $(cat "$STAGE/args.ah-tracefs-kprobe")"
echo "case 5 ok" >>"$LOG_FILE"

# ── 6. the BPF drop-in says what the grant discloses ─────────────────────────
run_installer "$REPO_ROOT" manage-bpf-debug-sudoers.sh render
[ "$RC" -eq 0 ] || fail "case 6: render failed (rc=$RC)"
for disclosed in \
  '# - read kernel addresses: a probe may record a pointer argument or return' \
  "# - watch other users: 'pipe' reads the system-wide trace buffer, every" \
  "#   kprobes group by name;" \
  '# - read the whole kernel log: dmesg runs as root, so kernel.dmesg_restrict'; do
  grep -qxF -- "$disclosed" "$OUT" || fail "case 6: the BPF drop-in does not say: $disclosed"
done
echo "case 6 ok" >>"$LOG_FILE"

echo PASS >>"$LOG_FILE"
