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

START_EPOCH="$(date +%s)"

CLAUDE_MODEL="${WSBENCH_CLAUDE_MODEL:-haiku}"
CODEX_MODEL="${WSBENCH_CODEX_MODEL:-gpt-5}"
CODEX_REASONING_EFFORT="${WSBENCH_CODEX_REASONING_EFFORT:-high}"
CODEX_INSTANCES="${WSBENCH_CODEX_INSTANCES:-10}"
CLAUDE_INSTANCES="${WSBENCH_CLAUDE_INSTANCES:-10}"
CACHE_FILES="${WSBENCH_CACHE_FILES:-1024}"
CACHE_FILE_SIZE_KIB="${WSBENCH_CACHE_FILE_SIZE_KIB:-128}"
TARGET_SECONDS_OVERRIDE="${WSBENCH_TARGET_SECONDS_OVERRIDE:-}"
AGENT_TIMEOUT_SECONDS="${WSBENCH_AGENT_TIMEOUT_SECONDS:-420}"

need python3
need jq
need grep
need codex
need claude
need timeout

for n in "$CODEX_INSTANCES" "$CLAUDE_INSTANCES" "$CACHE_FILES" "$CACHE_FILE_SIZE_KIB" "$AGENT_TIMEOUT_SECONDS"; do
  if ! [[ "$n" =~ ^[0-9]+$ ]]; then
    echo "expected non-negative integer env, got: $n" >&2
    exit 1
  fi
done

if [ "$CODEX_INSTANCES" -lt 1 ] || [ "$CLAUDE_INSTANCES" -lt 1 ]; then
  echo "WSBENCH_CODEX_INSTANCES and WSBENCH_CLAUDE_INSTANCES must both be >= 1" >&2
  exit 1
fi
if [ "$AGENT_TIMEOUT_SECONDS" -lt 60 ]; then
  echo "WSBENCH_AGENT_TIMEOUT_SECONDS must be >= 60, got: $AGENT_TIMEOUT_SECONDS" >&2
  exit 1
fi

INSTANCE_INDEX="${WSBENCH_INSTANCE_INDEX:-}"
if [ -z "$INSTANCE_INDEX" ]; then
  if ! INSTANCE_INDEX="$(instance_index_from_tmpdir)"; then
    echo "could not derive instance index from TMPDIR/TMP/TEMP" >&2
    exit 1
  fi
fi
if ! [[ "$INSTANCE_INDEX" =~ ^[0-9]+$ ]]; then
  echo "invalid instance index: $INSTANCE_INDEX" >&2
  exit 1
fi

TOTAL_INSTANCES=$((CODEX_INSTANCES + CLAUDE_INSTANCES))
if [ "$INSTANCE_INDEX" -ge "$TOTAL_INSTANCES" ]; then
  echo "instance index $INSTANCE_INDEX out of range for total instances $TOTAL_INSTANCES" >&2
  exit 1
fi

if [ "$INSTANCE_INDEX" -lt "$CODEX_INSTANCES" ]; then
  AGENT_KIND="codex"
else
  AGENT_KIND="claude"
fi

# 20 deterministic workload profiles spanning <1 minute to 5 minutes.
declare -a TARGET_SECONDS_BY_PROFILE=(
  45 58 71 84 97 110 123 136 149 162
  175 188 201 214 227 240 253 266 279 300
)
PROFILE_COUNT="${#TARGET_SECONDS_BY_PROFILE[@]}"
PROFILE_ID=$((INSTANCE_INDEX % PROFILE_COUNT))
TARGET_SECONDS="${TARGET_SECONDS_BY_PROFILE[$PROFILE_ID]}"

if [ -n "$TARGET_SECONDS_OVERRIDE" ]; then
  if ! [[ "$TARGET_SECONDS_OVERRIDE" =~ ^[1-9][0-9]*$ ]]; then
    echo "WSBENCH_TARGET_SECONDS_OVERRIDE must be a positive integer, got: $TARGET_SECONDS_OVERRIDE" >&2
    exit 1
  fi
  TARGET_SECONDS="$TARGET_SECONDS_OVERRIDE"
fi

PROJECT_ROOT=".wsbench_real_agent_project/profile-${PROFILE_ID}-i${INSTANCE_INDEX}"
mkdir -p "$PROJECT_ROOT/.agent-cache"

WSBENCH_PROFILE_ID="$PROFILE_ID" \
  WSBENCH_AGENT_KIND="$AGENT_KIND" \
  python3 - "$PROJECT_ROOT" <<'PY'
import json
import os
from pathlib import Path
import textwrap

project_root = Path(__import__("sys").argv[1])
profile_id = int(os.environ["WSBENCH_PROFILE_ID"])
agent_kind = os.environ["WSBENCH_AGENT_KIND"]

function_name = f"safe_divide_{profile_id:02d}"
error_message = f"Profile {profile_id}: denominator must not be zero"
docs_count = 40 + (profile_id * 20)
doc_size_kib = 4 + (profile_id % 5) * 2

(project_root / "src").mkdir(parents=True, exist_ok=True)
(project_root / "tests").mkdir(parents=True, exist_ok=True)
(project_root / "docs").mkdir(parents=True, exist_ok=True)
(project_root / ".agent-cache").mkdir(parents=True, exist_ok=True)

(project_root / "README.md").write_text(
    textwrap.dedent(
        f"""\
        # WorkspaceBench Mixed Real-LLM Workload

        profile_id={profile_id}
        agent_kind={agent_kind}
        docs_count={docs_count}
        doc_size_kib={doc_size_kib}
        """
    ),
    encoding="utf-8",
)

(project_root / "src" / "__init__.py").write_text("# Package marker.\n", encoding="utf-8")

(project_root / "src" / "task_logic.py").write_text(
    textwrap.dedent(
        f"""\
        def {function_name}(numerator, denominator):
            return numerator / denominator
        """
    ),
    encoding="utf-8",
)

(project_root / "tests" / "test_task_logic.py").write_text(
    textwrap.dedent(
        f"""\
        import unittest
        import src.task_logic as task_logic


        class TaskLogicTests(unittest.TestCase):
            def test_regular_division(self):
                self.assertEqual(task_logic.{function_name}(12, 3), 4)

            def test_profile_guard(self):
                with self.assertRaisesRegex(ValueError, "{error_message}"):
                    task_logic.{function_name}(5, 0)


        if __name__ == "__main__":
            unittest.main()
        """
    ),
    encoding="utf-8",
)

# Deterministic profile-specific corpus to increase file-system activity.
seed_unit = f"profile-{profile_id:02d}-agent-{agent_kind}\n"
payload = (seed_unit * ((doc_size_kib * 1024) // len(seed_unit) + 1))[: doc_size_kib * 1024]
for i in range(docs_count):
    (project_root / "docs" / f"doc-{i:04d}.txt").write_text(payload, encoding="utf-8")

meta = {
    "profile_id": profile_id,
    "agent_kind": agent_kind,
    "function_name": function_name,
    "error_message": error_message,
    "docs_count": docs_count,
    "doc_size_kib": doc_size_kib,
}
(project_root / ".agent-cache" / "meta.json").write_text(
    json.dumps(meta, sort_keys=True), encoding="utf-8"
)
PY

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

META_JSON="$PROJECT_ROOT/.agent-cache/meta.json"
FUNCTION_NAME="$(jq -r '.function_name' "$META_JSON")"
ERROR_MESSAGE="$(jq -r '.error_message' "$META_JSON")"

echo "workload_meta instance_index=$INSTANCE_INDEX agent=$AGENT_KIND profile=$PROFILE_ID target_seconds=$TARGET_SECONDS"

PROMPT=$(
  cat <<EOF
You are running inside a benchmark workspace.

Apply a minimal fix in the current directory only:
1. Edit src/task_logic.py so $FUNCTION_NAME(numerator, denominator) raises ValueError("$ERROR_MESSAGE") when denominator == 0.
2. Keep normal behavior unchanged for valid denominator values.
3. Run: python3 -m unittest discover -s tests -p 'test_*.py' -q
4. Run: python3 -m compileall -q src tests
5. Write .agent-cache/report.json with JSON object:
   {"status":"ok","profile_id":$PROFILE_ID,"agent":"$AGENT_KIND","function":"$FUNCTION_NAME"}

Reply with exactly: DONE
EOF
)

RESULT_PATH="$PROJECT_ROOT/.agent-cache/agent-result.json"
RESULT_JSONL="$PROJECT_ROOT/.agent-cache/agent-result.jsonl"

if [ "$AGENT_KIND" = "codex" ]; then
  if ! (
    cd "$PROJECT_ROOT"
    timeout "$AGENT_TIMEOUT_SECONDS" codex exec \
      --dangerously-bypass-approvals-and-sandbox \
      --json \
      -c "model_reasoning_effort=\"$CODEX_REASONING_EFFORT\"" \
      --model "$CODEX_MODEL" \
      "$PROMPT"
  ) >"$RESULT_JSONL"; then
    echo "codex run failed or timed out for instance=$INSTANCE_INDEX profile=$PROFILE_ID timeout_s=$AGENT_TIMEOUT_SECONDS" >&2
    exit 1
  fi

  python3 - "$RESULT_JSONL" <<'PY'
import json
import sys
from pathlib import Path

path = Path(sys.argv[1])
completed = False
for line in path.read_text(encoding="utf-8").splitlines():
    if not line.strip():
        continue
    obj = json.loads(line)
    t = obj.get("type")
    if t == "turn.completed":
        completed = True
    if t == "turn.failed":
        raise SystemExit(f"codex turn failed: {obj}")
if not completed:
    raise SystemExit("codex output missing turn.completed")
PY
else
  if ! (
    cd "$PROJECT_ROOT"
    timeout "$AGENT_TIMEOUT_SECONDS" claude \
      -p \
      --output-format json \
      --dangerously-skip-permissions \
      --model "$CLAUDE_MODEL" \
      "$PROMPT"
  ) >"$RESULT_PATH"; then
    echo "claude run failed or timed out for instance=$INSTANCE_INDEX profile=$PROFILE_ID timeout_s=$AGENT_TIMEOUT_SECONDS" >&2
    exit 1
  fi

  python3 - "$RESULT_PATH" <<'PY'
import json
import sys
from pathlib import Path

path = Path(sys.argv[1])
payload = json.loads(path.read_text(encoding="utf-8"))
if payload.get("subtype") != "success":
    raise SystemExit(f"claude run failed: {payload}")
PY
fi

(cd "$PROJECT_ROOT" && python3 -m unittest discover -s tests -p 'test_*.py' -q)
(cd "$PROJECT_ROOT" && python3 -m compileall -q src tests)

grep -q "raise ValueError(\"$ERROR_MESSAGE\")" "$PROJECT_ROOT/src/task_logic.py"
PROFILE_TAG="$(printf '%02d' "$PROFILE_ID")"
grep -R "profile-${PROFILE_TAG}" "$PROJECT_ROOT/docs" >/dev/null

python3 - "$PROJECT_ROOT/.agent-cache/report.json" "$PROFILE_ID" "$AGENT_KIND" "$FUNCTION_NAME" <<'PY'
import json
import sys
from pathlib import Path

report_path = Path(sys.argv[1])
profile_id = int(sys.argv[2])
agent = sys.argv[3]
function_name = sys.argv[4]

if not report_path.exists():
    raise SystemExit(f"missing report file: {report_path}")
data = json.loads(report_path.read_text(encoding="utf-8"))
if data.get("status") != "ok":
    raise SystemExit(f"unexpected report status: {data}")
if data.get("profile_id") != profile_id:
    raise SystemExit(f"unexpected report profile_id: {data}")
if data.get("agent") != agent:
    raise SystemExit(f"unexpected report agent: {data}")
if data.get("function") != function_name:
    raise SystemExit(f"unexpected report function: {data}")
PY

elapsed=$(($(date +%s) - START_EPOCH))
if [ "$elapsed" -lt "$TARGET_SECONDS" ]; then
  sleep $((TARGET_SECONDS - elapsed))
fi

final_elapsed=$(($(date +%s) - START_EPOCH))
echo "workload_done instance_index=$INSTANCE_INDEX agent=$AGENT_KIND profile=$PROFILE_ID elapsed_seconds=$final_elapsed target_seconds=$TARGET_SECONDS"
