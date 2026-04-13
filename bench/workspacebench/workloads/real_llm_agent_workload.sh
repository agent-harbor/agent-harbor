#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "missing dependency: $1" >&2
    exit 1
  fi
}

instance_index_from_tmpdir() {
  local tmp="${TMPDIR:-${TMP:-${TEMP:-}}}"
  if [ -z "$tmp" ]; then
    return 1
  fi
  local base
  base="$(basename "$tmp")"
  if [[ "$base" =~ ^instance-([0-9]+)$ ]]; then
    echo "${BASH_REMATCH[1]}"
    return 0
  fi
  return 1
}

AH_BIN="${WSBENCH_AH_BIN:-ah}"
LLM_AGENT="${WSBENCH_LLM_AGENT:-claude}"
LLM_MODEL="${WSBENCH_LLM_MODEL:-haiku}"
CACHE_FILES="${WSBENCH_CACHE_FILES:-1024}"
CACHE_FILE_SIZE_KIB="${WSBENCH_CACHE_FILE_SIZE_KIB:-128}"
INSTANCE_INDEX="${WSBENCH_INSTANCE_INDEX:-}"

need python3

if [[ "$AH_BIN" == */* ]]; then
  if [[ ! -x "$AH_BIN" ]]; then
    echo "WSBENCH_AH_BIN is not executable: $AH_BIN" >&2
    exit 1
  fi
else
  need "$AH_BIN"
fi

if ! [[ "$CACHE_FILES" =~ ^[1-9][0-9]*$ ]]; then
  echo "WSBENCH_CACHE_FILES must be a positive integer, got: $CACHE_FILES" >&2
  exit 1
fi
if ! [[ "$CACHE_FILE_SIZE_KIB" =~ ^[1-9][0-9]*$ ]]; then
  echo "WSBENCH_CACHE_FILE_SIZE_KIB must be a positive integer, got: $CACHE_FILE_SIZE_KIB" >&2
  exit 1
fi

if [ -z "$INSTANCE_INDEX" ]; then
  if ! INSTANCE_INDEX="$(instance_index_from_tmpdir)"; then
    INSTANCE_INDEX=0
  fi
fi
if ! [[ "$INSTANCE_INDEX" =~ ^[0-9]+$ ]]; then
  echo "WSBENCH_INSTANCE_INDEX must be a non-negative integer, got: $INSTANCE_INDEX" >&2
  exit 1
fi

PROJECT_ROOT=".wsbench_real_agent_project/i${INSTANCE_INDEX}"
mkdir -p "$PROJECT_ROOT/src" "$PROJECT_ROOT/tests" "$PROJECT_ROOT/.agent-cache"

cat >"$PROJECT_ROOT/README.md" <<'EOF'
# WorkspaceBench Real LLM Workload

Small Python project used to benchmark workspace setup plus real non-interactive agent runs.
EOF

cat >"$PROJECT_ROOT/src/__init__.py" <<'EOF'
# Package marker for unittest imports.
EOF

cat >"$PROJECT_ROOT/src/calculator.py" <<'EOF'
def add(a, b):
    return a + b


def subtract(a, b):
    return a - b


def multiply(a, b):
    return a * b


def divide(a, b):
    return a / b
EOF

cat >"$PROJECT_ROOT/tests/test_calculator.py" <<'EOF'
import unittest
import src.calculator as calculator


class CalculatorTests(unittest.TestCase):
    def test_add(self):
        self.assertEqual(calculator.add(2, 3), 5)

    def test_divide(self):
        self.assertEqual(calculator.divide(10, 2), 5)

    def test_divide_by_zero_raises_value_error(self):
        with self.assertRaisesRegex(ValueError, "Cannot divide by zero"):
            calculator.divide(10, 0)


if __name__ == "__main__":
    unittest.main()
EOF

WSBENCH_CACHE_FILES="$CACHE_FILES" \
  WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB" \
  python3 - <<'PY'
import hashlib
import os
from pathlib import Path

cache_root = Path(".wsbench_cache")
files = int(os.environ["WSBENCH_CACHE_FILES"])
kib = int(os.environ["WSBENCH_CACHE_FILE_SIZE_KIB"])
bytes_per_file = kib * 1024

def make_chunk(index: int, size: int) -> bytes:
    out = bytearray()
    counter = 0
    while len(out) < size:
        seed = f"{index}:{counter}".encode("utf-8")
        out.extend(hashlib.blake2b(seed, digest_size=32).digest())
        counter += 1
    return bytes(out[:size])

if cache_root.exists():
    existing = sorted(cache_root.glob("chunk-*.bin"))
    if len(existing) == files:
        print(f"cache_state=warm files={len(existing)} bytes_per_file={bytes_per_file}")
        raise SystemExit(0)

cache_root.mkdir(parents=True, exist_ok=True)
for i in range(files):
    (cache_root / f"chunk-{i:05d}.bin").write_bytes(make_chunk(i, bytes_per_file))
print(f"cache_state=generated files={files} bytes_per_file={bytes_per_file}")
PY

sync

echo "workload_meta instance_index=$INSTANCE_INDEX agent=$LLM_AGENT project_root=$PROJECT_ROOT"

PROMPT=$(
  cat <<'EOF'
You are running inside a benchmark workspace.

Apply a minimal fix in `__PROJECT_ROOT__` only:
1. Update `src/calculator.py` so `divide(a, b)` raises `ValueError("Cannot divide by zero")` when `b == 0`.
2. Run `python -m unittest discover -s tests -p 'test_*.py' -q` in `__PROJECT_ROOT__`.
3. Run `python -m compileall -q src tests` in `__PROJECT_ROOT__`.
4. Write `__PROJECT_ROOT__/.agent-cache/report.json` with JSON object:
   {"status":"ok","task":"divide-by-zero"}

Do not edit files outside `__PROJECT_ROOT__`.
Reply with exactly: DONE
EOF
)
PROMPT="${PROMPT//__PROJECT_ROOT__/$PROJECT_ROOT}"

MODEL_ARGS=()
case "$LLM_AGENT" in
claude)
  MODEL_ARGS=(--claude-model "$LLM_MODEL")
  ;;
codex)
  MODEL_ARGS=(--codex-model "$LLM_MODEL")
  ;;
copilot)
  MODEL_ARGS=(--copilot-model "$LLM_MODEL")
  ;;
gemini)
  MODEL_ARGS=(--gemini-model "$LLM_MODEL")
  ;;
*)
  if [[ -n "$LLM_MODEL" ]]; then
    MODEL_ARGS=(--model "$LLM_MODEL")
  fi
  ;;
esac

RESULT_JSON="$PROJECT_ROOT/.agent-cache/agent-result.json"
"$AH_BIN" agent start \
  --agent "$LLM_AGENT" \
  --non-interactive \
  --output-format json \
  --working-copy in-place \
  --fs-snapshots disable \
  "${MODEL_ARGS[@]}" \
  --prompt "$PROMPT" >"$RESULT_JSON"

python3 - "$RESULT_JSON" "$LLM_AGENT" <<'PY'
import json
import sys
from pathlib import Path

result_path = Path(sys.argv[1])
agent = sys.argv[2]
raw = result_path.read_text(encoding="utf-8")

if agent == "codex":
    parsed = 0
    for line_no, line in enumerate(raw.splitlines(), start=1):
        if not line.strip():
            continue
        try:
            json.loads(line)
        except json.JSONDecodeError as exc:
            raise SystemExit(f"invalid codex JSONL output at line {line_no}: {exc}") from exc
        parsed += 1

    if parsed == 0:
        raise SystemExit("codex output is empty")
else:
    payload = json.loads(raw)
    if payload.get("subtype") != "success":
        raise SystemExit(f"agent run failed: {payload}")
PY

(cd "$PROJECT_ROOT" && python3 -m unittest discover -s tests -p 'test_*.py' -q)
(cd "$PROJECT_ROOT" && python3 -m compileall -q src tests)

grep -q 'raise ValueError("Cannot divide by zero")' "$PROJECT_ROOT/src/calculator.py"
python3 - "$PROJECT_ROOT/.agent-cache/report.json" <<'PY'
import json
import sys
from pathlib import Path

report = Path(sys.argv[1])
data = json.loads(report.read_text(encoding="utf-8"))
if data.get("status") != "ok":
    raise SystemExit(f"unexpected report status: {data}")
PY
