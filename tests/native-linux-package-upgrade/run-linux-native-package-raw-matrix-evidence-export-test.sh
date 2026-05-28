#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="${AH_NATIVE_PACKAGE_RAW_MATRIX_EVIDENCE_EXPORT_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-raw-matrix-evidence-export/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'native_linux_package_raw_matrix_evidence_export_test failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  find "$EVIDENCE_DIR" -maxdepth 6 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort | sed -n '1,40p' >&2 || true
}
trap failure_report EXIT

log() {
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$HOST_LOG"
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    log "missing required command: $1"
    printf 'missing required command: %s\n' "$1" >&2
    exit 1
  fi
}

main() {
  need bash
  need python3

  log "raw matrix evidence export self-test dir: $EVIDENCE_DIR"

  python3 - "$REPO_ROOT" "$EVIDENCE_DIR" "$ASSERTIONS_JSON" <<'PY'
import json
import os
import re
import stat
import subprocess
import sys
from pathlib import Path
from typing import Any

repo_root = Path(sys.argv[1])
evidence_dir = Path(sys.argv[2])
assertions_path = Path(sys.argv[3])
script_dir = repo_root / "tests" / "native-linux-package-upgrade"
fixture_dir = evidence_dir / "fixtures"
fixture_dir.mkdir(parents=True, exist_ok=True)

UPGRADE_TARGETS = [
    "test-native-linux-deb-upgrade",
    "test-native-linux-rpm-upgrade",
    "test-native-linux-apk-upgrade",
    "test-native-linux-pacman-upgrade",
    "test-native-linux-deb-ai-tools-upgrade",
    "test-native-linux-rpm-ai-tools-upgrade",
    "test-native-linux-apk-ai-tools-upgrade",
    "test-native-linux-pacman-ai-tools-upgrade",
]
ROLLBACK_TARGETS = [
    "test-native-linux-deb-rollback-upgrade",
    "test-native-linux-rpm-rollback-upgrade",
    "test-native-linux-apk-rollback-upgrade",
    "test-native-linux-pacman-rollback-upgrade",
    "test-native-linux-deb-ai-tools-rollback-upgrade",
    "test-native-linux-rpm-ai-tools-rollback-upgrade",
    "test-native-linux-apk-ai-tools-rollback-upgrade",
    "test-native-linux-pacman-ai-tools-rollback-upgrade",
]
SENTINEL = "RAW-MATRIX-INLINE-DUMP-SENTINEL"

failures: list[str] = []
case_records: list[dict[str, Any]] = []


def write_text(path: Path, text: str, executable: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    if executable:
        path.chmod(path.stat().st_mode | stat.S_IXUSR)


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def require(condition: bool, message: str) -> None:
    if not condition:
        failures.append(message)


fixture_target_cmd = fixture_dir / "target-command.sh"
write_text(
    fixture_target_cmd,
    f"""#!/usr/bin/env bash
set -euo pipefail
target=${{1:?target required}}
root=${{AH_RAW_MATRIX_FIXTURE_ROOT:?}}
case_name=${{AH_RAW_MATRIX_FIXTURE_CASE:?}}
evidence="$root/$case_name/$target/evidence"
mkdir -p "$evidence"
printf 'target=%s\\n' "$target" >"$evidence/target.txt"
printf '{{"target":"%s","status":"available"}}\\n' "$target" >"$evidence/assertions.json"
printf 'evidence: %s\\n' "$evidence"
if [ "${{AH_RAW_MATRIX_FIXTURE_FAIL_TARGET:-}}" = "$target" ]; then
  printf '{SENTINEL} failure payload for %s\\n' "$target" >&2
  exit "${{AH_RAW_MATRIX_FIXTURE_FAIL_STATUS:-43}}"
fi
""",
    executable=True,
)


def output_text(output: subprocess.CompletedProcess[str]) -> str:
    return (output.stdout or "") + (output.stderr or "")


def parse_evidence(text: str) -> Path | None:
    matches = re.findall(r"^evidence:\s+(.+)$", text, flags=re.MULTILINE)
    if not matches:
        return None
    return Path(matches[-1].strip())


def matrix_namespace(wrapper: Path) -> Path:
    if "rollback" in wrapper.name:
        return repo_root / "target" / "test-logs" / "native-linux-package-rollback-matrix"
    return repo_root / "target" / "test-logs" / "native-linux-package-upgrade-matrix"


def summary_name(wrapper: Path) -> str:
    return "rollback-matrix-summary.json" if "rollback" in wrapper.name else "matrix-summary.json"


def expected_targets(wrapper: Path) -> list[str]:
    return ROLLBACK_TARGETS if "rollback" in wrapper.name else UPGRADE_TARGETS


def run_command_plan_case(name: str, wrapper: Path, env_overrides: dict[str, str]) -> None:
    stdout_path = evidence_dir / f"{name}.stdout.log"
    stderr_path = evidence_dir / f"{name}.stderr.log"
    namespace = matrix_namespace(wrapper)
    before = {path.name for path in namespace.iterdir()} if namespace.is_dir() else set()
    env = os.environ.copy()
    env.update(env_overrides)
    output = subprocess.run(
        [str(wrapper), "--print-command-plan"],
        cwd=repo_root,
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )
    after = {path.name for path in namespace.iterdir()} if namespace.is_dir() else set()
    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    record: dict[str, Any] = {
        "case": name,
        "status": output.returncode,
        "stdout_log": str(stdout_path),
        "stderr_log": str(stderr_path),
        "evidence_dir": None,
    }
    case_records.append(record)

    require(output.returncode == 0, f"{name}: command plan returned {output.returncode}")
    require(after == before, f"{name}: command plan created evidence directories: {sorted(after - before)}")
    require("evidence:" not in output_text(output), f"{name}: command plan printed an evidence line")
    try:
        plan = json.loads(output.stdout)
    except json.JSONDecodeError as error:
        failures.append(f"{name}: command plan output is not JSON: {error}")
        return
    record["command_plan"] = plan
    require(plan.get("self_test_mode") is False, f"{name}: command plan unexpectedly enabled self-test mode")
    require(plan.get("target_command") == "just", f"{name}: leaked override changed target command")
    require(plan.get("default_target_command") == "just", f"{name}: default target command changed")
    require(plan.get("targets") == expected_targets(wrapper), f"{name}: target plan mismatch")
    for bogus in env_overrides.values():
        require(bogus not in output.stdout, f"{name}: leaked override appeared in command plan output: {bogus}")


def run_matrix_case(
    name: str,
    wrapper: Path,
    self_test_env: dict[str, str],
    expected_status: int,
    expected_failed_target: str | None,
) -> None:
    stdout_path = evidence_dir / f"{name}.stdout.log"
    stderr_path = evidence_dir / f"{name}.stderr.log"
    env = os.environ.copy()
    env.update(
        {
            "AH_RAW_MATRIX_FIXTURE_ROOT": str(evidence_dir / "nested-fixtures"),
            "AH_RAW_MATRIX_FIXTURE_CASE": name,
        }
    )
    env.update(self_test_env)
    output = subprocess.run([str(wrapper)], cwd=repo_root, env=env, text=True, capture_output=True, check=False)
    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    text = output_text(output)
    parsed_evidence = parse_evidence(text)
    record: dict[str, Any] = {
        "case": name,
        "status": output.returncode,
        "stdout_log": str(stdout_path),
        "stderr_log": str(stderr_path),
        "evidence_dir": str(parsed_evidence) if parsed_evidence else None,
    }
    case_records.append(record)

    require(output.returncode == expected_status, f"{name}: returned {output.returncode}, expected {expected_status}")
    require(parsed_evidence is not None, f"{name}: output missing evidence line")
    require(SENTINEL not in text, f"{name}: failure output dumped full fixture log contents")
    if parsed_evidence is None:
        return
    require(parsed_evidence.is_dir(), f"{name}: reported evidence dir does not exist: {parsed_evidence}")

    summary_path = parsed_evidence / summary_name(wrapper)
    record["summary_json"] = str(summary_path)
    require(summary_path.is_file(), f"{name}: missing summary {summary_path.name}")
    if not summary_path.is_file():
        return
    summary = read_json(summary_path)
    results = summary.get("results") or []
    record["result_count"] = len(results)
    by_target = {record["target"]: record for record in results if isinstance(record, dict) and "target" in record}

    if expected_failed_target is None:
        require(set(by_target) == set(expected_targets(wrapper)), f"{name}: success target set mismatch")
        require(len(results) == len(expected_targets(wrapper)), f"{name}: expected all targets in summary")
        for target in expected_targets(wrapper):
            result = by_target.get(target)
            if result is None:
                continue
            require(result.get("status") == "passed", f"{name}: {target} status is not passed")
            require(result.get("exit_status") == 0, f"{name}: {target} exit_status is not 0")
            require(result.get("log_path"), f"{name}: {target} missing log_path")
            require(Path(str(result.get("log_path"))).is_file(), f"{name}: {target} log_path missing")
            evidence_value = result.get("evidence_dir")
            require(bool(evidence_value), f"{name}: {target} missing evidence_dir")
            if evidence_value:
                require(Path(str(evidence_value)).is_dir(), f"{name}: {target} evidence_dir missing")
    else:
        require(expected_failed_target in by_target, f"{name}: failure summary missing failed target")
        failed_result = by_target.get(expected_failed_target, {})
        failed_evidence = failed_result.get("evidence_dir")
        require(failed_result.get("status") == "failed", f"{name}: failed target status is not failed")
        require(failed_result.get("exit_status") == expected_status, f"{name}: failed target exit_status mismatch")
        require(bool(failed_evidence), f"{name}: failed target missing evidence_dir")
        if failed_evidence:
            require(Path(str(failed_evidence)).is_dir(), f"{name}: failed target evidence_dir missing")
            require(f"failed_evidence: {failed_evidence}" in text, f"{name}: host output missing failed_evidence")
        require(f"failed_target: {expected_failed_target}" in text, f"{name}: host output missing failed_target")
        require(re.search(r"failed_log: .+ \([1-9][0-9]* bytes\)", text), f"{name}: host output missing failed_log byte size")
        require(re.search(r"^log: .+ \([1-9][0-9]* bytes\)", text, flags=re.MULTILINE), f"{name}: host output missing log-size summaries")
        require(len(results) < len(expected_targets(wrapper)), f"{name}: failure summary was not incremental")


upgrade_wrapper = script_dir / "run-linux-native-package-matrix.sh"
rollback_wrapper = script_dir / "run-linux-native-package-rollback-matrix.sh"
upgrade_common = {
    "AH_NATIVE_PACKAGE_MATRIX_SELF_TEST": "1",
    "AH_NATIVE_PACKAGE_MATRIX_TARGET_CMD": str(fixture_target_cmd),
}
rollback_common = {
    "AH_NATIVE_PACKAGE_ROLLBACK_MATRIX_SELF_TEST": "1",
    "AH_NATIVE_PACKAGE_ROLLBACK_MATRIX_TARGET_CMD": str(fixture_target_cmd),
}

run_command_plan_case(
    "upgrade-ignores-leaked-overrides-without-self-test",
    upgrade_wrapper,
    {"AH_NATIVE_PACKAGE_MATRIX_TARGET_CMD": "/definitely/not/the/raw-upgrade-fixture"},
)
run_command_plan_case(
    "rollback-ignores-leaked-overrides-without-self-test",
    rollback_wrapper,
    {"AH_NATIVE_PACKAGE_ROLLBACK_MATRIX_TARGET_CMD": "/definitely/not/the/raw-rollback-fixture"},
)
run_matrix_case("upgrade-success", upgrade_wrapper, upgrade_common, 0, None)
run_matrix_case("rollback-success", rollback_wrapper, rollback_common, 0, None)
run_matrix_case(
    "upgrade-failure",
    upgrade_wrapper,
    {**upgrade_common, "AH_RAW_MATRIX_FIXTURE_FAIL_TARGET": UPGRADE_TARGETS[1], "AH_RAW_MATRIX_FIXTURE_FAIL_STATUS": "41"},
    41,
    UPGRADE_TARGETS[1],
)
run_matrix_case(
    "rollback-failure",
    rollback_wrapper,
    {**rollback_common, "AH_RAW_MATRIX_FIXTURE_FAIL_TARGET": ROLLBACK_TARGETS[1], "AH_RAW_MATRIX_FIXTURE_FAIL_STATUS": "47"},
    47,
    ROLLBACK_TARGETS[1],
)

payload = {
    "status": "failed" if failures else "passed",
    "evidence_dir": str(evidence_dir),
    "cases": case_records,
    "failures": failures,
}
write_json(assertions_path, payload)

if failures:
    for failure in failures[:30]:
        print(f"failure: {failure}", file=sys.stderr)
    if len(failures) > 30:
        print(f"failure: ... {len(failures) - 30} more", file=sys.stderr)
    raise SystemExit(1)
PY

  trap - EXIT
  printf 'native_linux_package_raw_matrix_evidence_export_test passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
