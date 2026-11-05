#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Integration test for `claude-code-setup` and `claude-code-session-start`
# (the Claude Code cloud bootstrap). Runs unprivileged in a throwaway HOME,
# bin dir and state dir, so it needs no Docker and touches nothing global.
#
# Usage: setup-tests/claude-code-setup-test.sh   (or `just legacy-test-claude-code-setup`)
#
# Per the repository's test guidelines, all output goes to a unique log file;
# on failure its path and size are printed.

set -uo pipefail

AH_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/ah-claude-setup-test.XXXXXX")"
LOG="$WORK/test.log"
PASSED=0

fail() {
  echo "FAIL: $*" >>"$LOG"
  echo "claude-code-setup test FAILED: $*" >&2
  echo "log: $LOG ($(wc -c <"$LOG") bytes)" >&2
  exit 1
}
check() {
  local desc="$1"
  shift
  if "$@" >>"$LOG" 2>&1; then
    PASSED=$((PASSED + 1))
    echo "ok: $desc" >>"$LOG"
  else
    fail "$desc"
  fi
}

export HOME="$WORK/home"
export AH_BIN_DIR="$WORK/bin"
export AH_STATE_DIR="$WORK/state"
unset CLAUDE_CONFIG_DIR EXTRAS NIX CLAUDE_ENV_FILE CLAUDE_CODE_REMOTE AH_FORCE_SESSION_START
mkdir -p "$HOME/.claude"

# Pre-existing user content that the setup must preserve.
printf 'Keep this user preference.\n' >"$HOME/.claude/CLAUDE.md"
printf '{"model": "opus", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true"}]}]}}\n' \
  >"$HOME/.claude/settings.json"

# --- claude-code-setup -----------------------------------------------------

check "setup exits 0" "$AH_DIR/claude-code-setup"
check "setup is idempotent" "$AH_DIR/claude-code-setup"

check "get-task linked" test -L "$AH_BIN_DIR/get-task"
check "start-work linked" test -L "$AH_BIN_DIR/start-work"
check "CLAUDE.md keeps user content" grep -q 'Keep this user preference.' "$HOME/.claude/CLAUDE.md"
check "CLAUDE.md has exactly one Agent Harbor block" \
  test "$(grep -c '<!-- agent-harbor:begin -->' "$HOME/.claude/CLAUDE.md")" -eq 1
check "CLAUDE.md uses autopush by default" grep -q '`get-task --autopush`' "$HOME/.claude/CLAUDE.md"

check "settings.json keeps other keys and hooks, registers hook once" ruby -rjson -e '
  s = JSON.parse(File.read(ARGV[0]))
  exit 1 unless s["model"] == "opus" && s["hooks"]["Stop"].length == 1
  cmds = s["hooks"]["SessionStart"].flat_map { |g| g["hooks"] }.map { |h| h["command"] }
  exit 1 unless cmds.count(ARGV[1]) == 1
' "$HOME/.claude/settings.json" "$AH_DIR/claude-code-session-start"

AH_AUTOPUSH=0 "$AH_DIR/claude-code-setup" >>"$LOG" 2>&1
check "AH_AUTOPUSH=0 switches to plain get-task" grep -q '`get-task` under' "$HOME/.claude/CLAUDE.md"
check "AH_AUTOPUSH=0 rewrite keeps one block" \
  test "$(grep -c '<!-- agent-harbor:begin -->' "$HOME/.claude/CLAUDE.md")" -eq 1

# --- a repository on an Agent Harbor task branch ---------------------------

REPO="$WORK/repo"
git init -q -b main "$REPO"
git -C "$REPO" config user.email test@example.invalid
git -C "$REPO" config user.name "AH Test"
git -C "$REPO" commit -q --allow-empty -m "initial"
git -C "$REPO" checkout -q -b feature-x
mkdir -p "$REPO/.agents/tasks/2026/01"
cat >"$REPO/.agents/tasks/2026/01/01-0000-feature-x" <<'EOF'
@agents-setup FOO=bar "SPACED=a b $HOME" PATH=/evil
Implement feature X.
EOF
git -C "$REPO" add .agents/tasks
git -C "$REPO" commit -q -m $'Start-Agent-Branch: feature-x\nTarget-Remote: https://example.invalid/repo.git'
# Project hook that records each run, to verify the once-per-VM guard.
cat >"$REPO/.agents/claude-code-setup" <<EOF
#!/usr/bin/env bash
echo run >>"$WORK/project-hook-runs"
EOF
git -C "$REPO" add .agents/claude-code-setup
git -C "$REPO" commit -q -m "add project hook"

# --- claude-code-session-start ---------------------------------------------

ENV_FILE="$WORK/claude-env"
: >"$ENV_FILE"
run_hook() {
  (cd "$REPO" && CLAUDE_PROJECT_DIR="$REPO" CLAUDE_ENV_FILE="$ENV_FILE" "$@" \
    "$AH_DIR/claude-code-session-start" </dev/null)
}

OUT="$(run_hook env -u CLAUDE_CODE_REMOTE)"
check "hook is a no-op outside cloud sessions" test -z "$OUT" -a ! -s "$ENV_FILE"

OUT="$(run_hook env CLAUDE_CODE_REMOTE=true 2>>"$LOG")"
check "hook succeeds in a cloud session" test $? -eq 0
check "hook prints a one-line status" test "$(printf '%s\n' "$OUT" | wc -l)" -eq 1
check "env file exports FOO" grep -qx 'export FOO=bar' "$ENV_FILE"
check "env file never exports blocked PATH" bash -c "! grep -q '^export PATH=' '$ENV_FILE'"
check "env file values survive sourcing verbatim" \
  env -i HOME=/nonexistent bash -c ". '$ENV_FILE' && [ \"\$SPACED\" = 'a b \$HOME' ]"
check "project hook ran once" test "$(wc -l <"$WORK/project-hook-runs")" -eq 1

run_hook env CLAUDE_CODE_REMOTE=true >>"$LOG" 2>&1
check "project hook not re-run on resume" test "$(wc -l <"$WORK/project-hook-runs")" -eq 1

check "get-task works through the PATH symlink" \
  bash -c "cd '$REPO' && '$AH_BIN_DIR/get-task' | grep -q 'Implement feature X.'"

# Failure reporting: a failing project hook must surface on stderr, exit
# non-zero and leave the marker unset so it is retried next start.
rm -rf "$AH_STATE_DIR/session-setup"
printf '#!/usr/bin/env bash\nexit 3\n' >"$REPO/.agents/common-post-setup"
if run_hook env CLAUDE_CODE_REMOTE=true >>"$LOG" 2>"$WORK/hook-stderr"; then
  fail "hook should fail when a project hook fails"
fi
check "failure names the step and the log" grep -q '.agents/common-post-setup.*Log:' "$WORK/hook-stderr"
check "failed run leaves no marker" bash -c "! ls '$AH_STATE_DIR/session-setup/'*.done 2>/dev/null"

echo "claude-code-setup test passed ($PASSED checks). log: $LOG"
