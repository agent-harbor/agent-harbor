#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Checks of the isolating test runners themselves, with fake editors (no real
# Neovim, Vim or Emacs starts):
#
#   ide-plugins/nvim/tests/run_isolated_selftest.sh
#
# 1. The Emacs runner passes the editor's exit status through and removes its
#    temporary root (it once `exec`ed Emacs, so its EXIT trap never ran).
# 2. A SIGTERM to the Neovim runner reaches the editor while its root still
#    exists, and the root is removed once the editor has exited.
# 3. The same for the Emacs runner.
#
# Prints one line per check; exits non-zero on a failure. The scratch
# directory is printed on failure and removed on success.
set -uo pipefail

tests_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
ide_dir="$(cd "$tests_dir/../.." && pwd -P)"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/ah-runner-selftest.XXXXXX")"
failed=0

check() {
  local name="$1"
  shift
  if "$@"; then
    echo "ok    $name"
  else
    echo "FAIL  $name"
    failed=1
  fi
}

# A fake editor: records its root, signals readiness, and on SIGTERM records
# whether the root still exists. Exits with $FAKE_STATUS when not signalled.
cat >"$scratch/fake-editor" <<'EOF'
#!/usr/bin/env bash
out="$FAKE_OUT"
echo "$AH_IDE_TEST_ISOLATED" >"$out/root"
trap 'if [ -d "$AH_IDE_TEST_ISOLATED" ]; then echo present; else echo gone; fi >"$out/on-term"; exit 143' TERM
touch "$out/ready"
if [ -n "${FAKE_WAIT:-}" ]; then
  for _ in $(seq 1 200); do sleep 0.05; done
fi
exit "${FAKE_STATUS:-0}"
EOF
chmod +x "$scratch/fake-editor"

# 1. Emacs runner: exit status passed through, root removed.
mkdir -p "$scratch/1/tmp" "$scratch/1/out"
TMPDIR="$scratch/1/tmp" FAKE_OUT="$scratch/1/out" FAKE_STATUS=3 AH_TEST_EMACS="$scratch/fake-editor" \
  "$ide_dir/emacs/tests/run-isolated.sh" "$scratch/none-test.el" >/dev/null 2>&1
status=$?
check "emacs runner passes the exit status through" test "$status" -eq 3
check "emacs runner removes its root" test -z "$(ls -A "$scratch/1/tmp")"

# 2 and 3. SIGTERM: forwarded while the root exists, root removed after.
signal_check() {
  local label="$1" runner="$2" variable="$3" target="$4" dir="$scratch/$1"
  mkdir -p "$dir/tmp" "$dir/out"
  env TMPDIR="$dir/tmp" FAKE_OUT="$dir/out" FAKE_WAIT=1 "$variable=$scratch/fake-editor" \
    "$runner" "$target" >/dev/null 2>&1 &
  local runner_pid=$!
  for _ in $(seq 1 100); do
    [ -e "$dir/out/ready" ] && break
    sleep 0.05
  done
  kill -TERM "$runner_pid"
  wait "$runner_pid" 2>/dev/null
  check "$label runner forwards SIGTERM while the root exists" \
    test "$(cat "$dir/out/on-term" 2>/dev/null)" = present
  check "$label runner removes the root after the editor exits" \
    test -z "$(ls -A "$dir/tmp")"
}
signal_check nvim "$ide_dir/nvim/tests/run-isolated.sh" AH_TEST_NVIM "$scratch/none_spec.lua"
signal_check emacs "$ide_dir/emacs/tests/run-isolated.sh" AH_TEST_EMACS "$scratch/none-test.el"

if [ "$failed" -ne 0 ]; then
  echo "runner self-test failed; scratch kept at $scratch"
  exit 1
fi
rm -rf "$scratch"
