#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Capture per-version agent-requests archives for one agent by driving the real
# per-version binary through the session_file_ahr_agreement scenario against the
# mock LLM proxy. This script is PURE ORCHESTRATION: build once, loop versions,
# run the pre-built test binary with the per-version binary override, and hand
# each run's consolidated request log to the ONE Rust corpus-refresh tool
# (`capture-agent-request-fixtures`). All extraction, canonicalisation, and
# change-point dedup live in Rust — there is no bash canon_tools() and no
# separate python extractor.
#
# KEY DESIGN (per the repo rule "build binaries in the justfile before running
# tests, never inside the test loop"): the acp-client-runs-scenario test binary
# and the capture-agent-request-fixtures binary are each built EXACTLY ONCE up
# front. The per-version loop then only RE-RUNS the pre-built artifacts, changing
# only the AH_<AGENT>_BINARY runtime env var (which build.rs does NOT list as
# rerun-if-env-changed, so it never triggers a rebuild).
#
# WHERE THE CAPTURE RUNS (this is not a detail): a capture turns whatever the
# agent sent into a COMMITTED fixture, and agents discover instruction files by
# walking their ancestor directories. Run under $HOME, the walk reaches the
# developer's own CLAUDE.md / AGENTS.md and the recording carries it — see
# issues/2026-09-30-recorded-agent-request-fixtures-carry-personal-files.org.
# AH_AGENT_ARCHIVE_CAPTURE tells the agreement harness this is a capture, so it
# roots the agent workspace outside $HOME.
#
# Usage (run inside `nix develop`, from the repo root):
#   just capture-agent-archive <agent> [version...]
# With no versions, captures every in-window version the Nix matrix builds for
# this platform. The `just` recipe wraps this script in
# scripts/run-test-suite.sh, which is what sets the per-worktree tmux socket
# (the isolation the nextest resource guard exists to enforce) and runs the
# capture under the host's RunQuota lease.
set -uo pipefail

AGENT="${1:?usage: capture-agent-archives.sh <agent> [version...]}"
shift || true

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
CORPUS="$ROOT/crates/llm-api-proxy/tests/fixtures/recorded-agent-requests"
ARCHIVES="$ROOT/agent-requests"
SYS="$(nix eval --raw --impure --expr 'builtins.currentSystem')"

if [ "${AH_TEST_RESOURCE_GUARD:-}" != "1" ]; then
  echo "error: run this through \`just capture-agent-archive <agent> [version...]\`." >&2
  echo "       It wraps the script in scripts/run-test-suite.sh, which sets the" >&2
  echo "       per-worktree tmux socket the nextest guard requires." >&2
  exit 2
fi

# Mark every nested test run as a capture: the agreement harness roots its
# agent workspace outside $HOME when it sees this.
export AH_AGENT_ARCHIVE_CAPTURE=1

# Per-agent config: binary name, override env var, test filter, log basename.
case "$AGENT" in
opencode)
  BIN=opencode
  ENVV=AH_OPENCODE_BINARY
  TEST=session_file_agreement_opencode
  NAME=opencode
  ;;
goose)
  BIN=goose
  ENVV=AH_GOOSE_BINARY
  TEST=session_file_agreement_goose
  NAME=goose
  ;;
gemini)
  BIN=gemini
  ENVV=AH_GEMINI_BINARY
  TEST=session_file_agreement_gemini
  NAME=gemini
  ;;
qwen)
  BIN=qwen
  ENVV=AH_QWEN_BINARY
  TEST=session_file_agreement_qwen
  NAME=qwen
  ;;
copilot)
  BIN=copilot
  ENVV=AH_COPILOT_BINARY
  TEST=session_file_agreement_copilot
  NAME=copilot
  ;;
amp)
  BIN=amp
  ENVV=AH_AMP_BINARY
  TEST=session_file_agreement_amp
  NAME=amp
  ;;
grok)
  BIN=grok
  ENVV=AH_GROK_BINARY
  TEST=session_file_agreement_grok
  NAME=grok
  ;;
*)
  echo "unsupported agent: $AGENT" >&2
  exit 2
  ;;
esac
# Where the agreement harness writes its consolidated request log. The name
# carries a per-run uuid (agreement_diagnostic_paths in
# session_file_ahr_agreement.rs), so the loop clears this agent's logs before
# each run and takes the newest one afterwards rather than naming a fixed file.
LOGDIR="$ROOT/target/test-logs/acp-client-runs-scenario/session-file-agreement"
LOGGLOB="$LOGDIR/${NAME}-*.requests.jsonl"

# Resolve the version list. With args, capture exactly those (in the given
# order). Otherwise read the CHRONOLOGICAL in-window order straight from the
# `<agent> = [ ... ]` list in nix/agent-versions.nix. That order is
# authoritative — NOT a naive semver sort and NOT `builtins.attrNames` (which
# sorts alphabetically): amp's `0.0.<epoch>-g<sha>` and grok's calendar/opaque
# tags break naive semver ordering, so the change-point walk must trust the Nix
# list order verbatim.
VERSIONS=("$@")
if [ "${#VERSIONS[@]}" -eq 0 ]; then
  mapfile -t VERSIONS < <(
    python3 - "$AGENT" "$ROOT/nix/agent-versions.nix" <<'PY'
import re, sys
key, nix_path = sys.argv[1], sys.argv[2]
text = open(nix_path, encoding="utf-8").read()
m = re.search(r'^\s*' + re.escape(key) + r'\s*=\s*\[(.*?)\]\s*;', text, re.M | re.S)
if m:
    for v in re.findall(r'"([^"]+)"', m.group(1)):
        print(v)
PY
  )
fi
echo "capturing ${#VERSIONS[@]} ${AGENT} version(s) on ${SYS} (change-point mode)"

# ---- BUILD ONCE (the rule) -------------------------------------------------
echo "=== build capture-agent-request-fixtures once ==="
cargo build -p llm-api-proxy --bin capture-agent-request-fixtures || exit 1
# Ask cargo where it put the binary. The dev shell points CARGO_TARGET_DIR at a
# shared cache outside the worktree, and `.cargo/config.toml` can move it too,
# so a hardcoded "$ROOT/target/debug" silently misses it.
TARGET_DIR="$(cargo metadata --format-version 1 --no-deps |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
FIXTURES="$TARGET_DIR/debug/capture-agent-request-fixtures"
if [ ! -x "$FIXTURES" ]; then
  echo "error: capture-agent-request-fixtures not found at $FIXTURES" >&2
  exit 1
fi
echo "=== build acp-client-runs-scenario test binary once ==="
cargo build --tests -p acp-client-runs-scenario || exit 1

# CAPTURE: run each version and hand its consolidated request log to the Rust
# extractor, which writes the network-free replay input
# ($CORPUS/$AGENT/$V/request.json). The change-point dedup happens in a single
# Rust pass AFTER the loop (project_change_points), which keeps only the versions
# where the canonical tool schema changes and prunes the redundant corpus +
# archive dirs.
fail=0
CAPTURED=()
for V in "${VERSIONS[@]}"; do
  echo "=== [$V] resolve store path ==="
  STORE="$(nix build --no-link --print-out-paths \
    ".#legacyPackages.${SYS}.${AGENT}-versions.\"${V}\"" 2>/dev/null)"
  if [ -z "$STORE" ] || [ ! -x "$STORE/bin/$BIN" ]; then
    echo "!!! [$V] no built binary (store=$STORE)"
    fail=1
    continue
  fi
  # shellcheck disable=SC2086  # LOGGLOB must stay unquoted: it is a glob.
  rm -f $LOGGLOB
  # Re-run the PRE-BUILT test binary; only the env var changes -> no rebuild.
  # Keep the output: a failed capture is diagnosed from the agreement run, and
  # discarding it turns every failure into "rc=N" with nowhere to look.
  RUNLOG="$ROOT/target/agent-archive-capture/${AGENT}-${V}.log"
  mkdir -p "$(dirname "$RUNLOG")"
  env "$ENVV=$STORE/bin/$BIN" \
    cargo nextest run -p acp-client-runs-scenario \
    -E "test(${TEST})" --no-fail-fast >"$RUNLOG" 2>&1
  rc=$?
  if [ $rc -ne 0 ]; then
    echo "!!! [$V] agreement test FAILED rc=$rc (log: $RUNLOG)"
    fail=1
    continue
  fi
  # shellcheck disable=SC2086  # LOGGLOB must stay unquoted: it is a glob.
  LOG="$(ls -t $LOGGLOB 2>/dev/null | head -1)"
  if [ -z "$LOG" ] || [ ! -f "$LOG" ]; then
    echo "!!! [$V] no request log produced under $LOGDIR (run log: $RUNLOG)"
    fail=1
    continue
  fi
  if "$FIXTURES" from-log --log "$LOG" --agent "$AGENT" --version "$V" --corpus "$CORPUS"; then
    CAPTURED+=("$V")
  else
    echo "!!! [$V] extract failed"
    fail=1
  fi
done

# ---- CHANGE-POINT PROJECTION (single Rust pass) ----------------------------
# Walk the full version order; keep a tools.json only where the canonical tool
# schema changes, pruning redundant corpus + archive dirs so the committed
# corpus holds only change points.
if [ "${#CAPTURED[@]}" -gt 0 ]; then
  ORDER="$(
    IFS=,
    echo "${VERSIONS[*]}"
  )"
  echo "=== change-point projection ($AGENT) ==="
  "$FIXTURES" change-point --agent "$AGENT" --order "$ORDER" \
    --corpus "$CORPUS" --out "$ARCHIVES" || fail=1
fi

echo "=== ALL DONE (fail=$fail) ==="
exit $fail
