#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Capture per-version agent-requests archives for one agent by driving the real
# per-version binary through the session_file_ahr_agreement scenario against the
# mock LLM proxy, extracting its first tool-bearing request, and recording the
# canonical tools.json.
#
# KEY DESIGN (per the repo rule "build binaries in the justfile before running
# tests, never inside the test loop"): the acp-client-runs-scenario test binary
# and the ah-agent-archive-recorder binary are each built EXACTLY ONCE up front.
# The per-version loop then only RE-RUNS the pre-built artifacts, changing only
# the AH_<AGENT>_BINARY runtime env var (which build.rs does NOT list as
# rerun-if-env-changed, so it never triggers a rebuild). This avoids the
# feature-unification churn that rebuilt ~48 crates per version when cargo was
# re-invoked (test profile vs `cargo run --release` recorder) inside the loop.
#
# Usage (run inside `nix develop`, from the repo root):
#   AH_TEST_RESOURCE_GUARD=1 scripts/capture-agent-archives.sh <agent> [version...]
# With no versions, captures every in-window version the Nix matrix builds for
# this platform.
set -uo pipefail

AGENT="${1:?usage: capture-agent-archives.sh <agent> [version...]}"
shift || true

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
CORPUS="$ROOT/crates/llm-api-proxy/tests/fixtures/recorded-agent-requests"
ARCHIVES="$ROOT/agent-requests"
EXTRACT="$ROOT/scripts/extract-agent-request.py"
SYS="$(nix eval --raw --impure --expr 'builtins.currentSystem')"
export AH_TEST_RESOURCE_GUARD=1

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
LOG="$ROOT/tests/e2e-tests/acp-client-runs-scenario/target/session-file-agreement-logs/${NAME}-requests.jsonl"

# Resolve the version list (args, else the Nix matrix's per-platform attrnames).
VERSIONS=("$@")
if [ "${#VERSIONS[@]}" -eq 0 ]; then
  mapfile -t VERSIONS < <(nix eval --json \
    ".#legacyPackages.${SYS}.${AGENT}-versions" --apply 'builtins.attrNames' |
    python3 -c 'import json,sys; [print(v) for v in json.load(sys.stdin)]')
fi
echo "capturing ${#VERSIONS[@]} ${AGENT} version(s) on ${SYS}"

# ---- BUILD ONCE (the rule) -------------------------------------------------
echo "=== build recorder (release) once ==="
cargo build --release -p ah-agent-archive-recorder --bin ah-agent-archive-recorder || exit 1
RECORDER="$ROOT/target/release/ah-agent-archive-recorder"
echo "=== build acp-client-runs-scenario test binary once ==="
cargo build --tests -p acp-client-runs-scenario || exit 1

fail=0
for V in "${VERSIONS[@]}"; do
  echo "=== [$V] resolve store path ==="
  STORE="$(nix build --no-link --print-out-paths \
    ".#legacyPackages.${SYS}.${AGENT}-versions.\"${V}\"" 2>/dev/null)"
  if [ -z "$STORE" ] || [ ! -x "$STORE/bin/$BIN" ]; then
    echo "!!! [$V] no built binary (store=$STORE)"
    fail=1
    continue
  fi
  rm -f "$LOG"
  # Re-run the PRE-BUILT test binary; only the env var changes -> no rebuild.
  env "$ENVV=$STORE/bin/$BIN" \
    cargo nextest run -p acp-client-runs-scenario \
    -E "test(${TEST})" --no-fail-fast >/dev/null 2>&1
  rc=$?
  if [ $rc -ne 0 ]; then
    echo "!!! [$V] agreement test FAILED rc=$rc"
    fail=1
    continue
  fi
  if [ ! -f "$LOG" ]; then
    echo "!!! [$V] no request log produced"
    fail=1
    continue
  fi
  python3 "$EXTRACT" "$LOG" "$CORPUS/$AGENT/$V/request.json" ||
    {
      echo "!!! [$V] extract failed"
      fail=1
      continue
    }
  "$RECORDER" "$AGENT" "$V" --install-dir "$STORE" \
    --output-dir "$ARCHIVES" --corpus-dir "$CORPUS" >/dev/null ||
    {
      echo "!!! [$V] record failed"
      fail=1
      continue
    }
  NT="$(python3 -c "import json;print(len(json.load(open('$ARCHIVES/$AGENT/$V/tools.json'))))" 2>/dev/null)"
  echo ">>> [$V] DONE tools=$NT"
done

echo "=== ALL DONE (fail=$fail) ==="
exit $fail
