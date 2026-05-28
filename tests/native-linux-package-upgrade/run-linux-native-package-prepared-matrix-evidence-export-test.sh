#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="${AH_NATIVE_PACKAGE_PREPARED_MATRIX_EVIDENCE_EXPORT_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-prepared-matrix-evidence-export/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'native_linux_package_prepared_matrix_evidence_export_test failed\n' >&2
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

  log "prepared matrix evidence export self-test dir: $EVIDENCE_DIR"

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

UPGRADE_VARS = [
    "AH_DEB_UPGRADE_DISTRO",
    "AH_RPM_UPGRADE_DISTRO",
    "AH_APK_UPGRADE_DISTRO",
    "AH_PACMAN_UPGRADE_DISTRO",
    "AH_DEB_AI_TOOLS_UPGRADE_DISTRO",
    "AH_RPM_AI_TOOLS_UPGRADE_DISTRO",
    "AH_APK_AI_TOOLS_UPGRADE_DISTRO",
    "AH_PACMAN_AI_TOOLS_UPGRADE_DISTRO",
]
ROLLBACK_VARS = [
    "AH_DEB_ROLLBACK_UPGRADE_DISTRO",
    "AH_RPM_ROLLBACK_UPGRADE_DISTRO",
    "AH_APK_ROLLBACK_UPGRADE_DISTRO",
    "AH_PACMAN_ROLLBACK_UPGRADE_DISTRO",
    "AH_DEB_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO",
    "AH_RPM_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO",
    "AH_APK_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO",
    "AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO",
]

failures: list[str] = []
case_records: list[dict[str, Any]] = []


def write_text(path: Path, text: str, executable: bool = False) -> None:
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


def shell_array(values: list[str]) -> str:
    return " ".join(values)


prepare_script = fixture_dir / "prepare.sh"
validate_script = fixture_dir / "validate.sh"
upgrade_matrix_script = fixture_dir / "upgrade-matrix.sh"
rollback_matrix_script = fixture_dir / "rollback-matrix.sh"

write_text(
    prepare_script,
    f"""#!/usr/bin/env bash
set -euo pipefail
root=${{AH_PREPARED_MATRIX_FIXTURE_ROOT:?}}
case_name=${{AH_PREPARED_MATRIX_FIXTURE_CASE:?}}
evidence="$root/$case_name/prepare-evidence"
env_file="$evidence/env.sh"
mkdir -p "$evidence"
for var in {shell_array(UPGRADE_VARS)}; do
  printf "export %s='agent-harbor/native-linux-package-base:%s-%s'\\n" "$var" "$case_name" "$var" >>"$env_file"
done
printf 'evidence: %s\\n' "$evidence"
printf 'env_file: %s\\n' "$env_file"
if [ "${{AH_PREPARED_MATRIX_FIXTURE_FAIL_STEP:-}}" = "prepare" ]; then
  printf 'LOG-HYGIENE-INLINE-DUMP-SENTINEL prepare failure payload\\n' >&2
  exit 17
fi
""",
    executable=True,
)

write_text(
    validate_script,
    """#!/usr/bin/env bash
set -euo pipefail
env_file=${1:?env file required}
root=${AH_PREPARED_MATRIX_FIXTURE_ROOT:?}
case_name=${AH_PREPARED_MATRIX_FIXTURE_CASE:?}
evidence="$root/$case_name/validate-evidence"
mkdir -p "$evidence"
cp "$env_file" "$evidence/validated-env.sh"
printf 'evidence: %s\n' "$evidence"
if [ "${AH_PREPARED_MATRIX_FIXTURE_FAIL_STEP:-}" = "validate" ]; then
  printf 'LOG-HYGIENE-INLINE-DUMP-SENTINEL validate failure payload\n' >&2
  exit 23
fi
""",
    executable=True,
)


def matrix_script(vars_: list[str], summary_name: str, exit_status: int) -> str:
    return f"""#!/usr/bin/env bash
set -euo pipefail
python3 - "$AH_PREPARED_MATRIX_FIXTURE_ROOT" "$AH_PREPARED_MATRIX_FIXTURE_CASE" "{summary_name}" "{exit_status}" {' '.join(vars_)} <<'MATRIXPY'
import json
import os
import sys
from pathlib import Path

root = Path(sys.argv[1])
case_name = sys.argv[2]
summary_name = sys.argv[3]
exit_status = int(sys.argv[4])
vars_ = sys.argv[5:]
evidence = root / case_name / "matrix-evidence"
evidence.mkdir(parents=True, exist_ok=True)
results = [{{"target": f"fixture-{{index}}", "status": "passed", "evidence_dir": str(evidence / f"case-{{index}}")}} for index in range(8)]
for result in results:
    Path(result["evidence_dir"]).mkdir(parents=True, exist_ok=True)
(evidence / summary_name).write_text(json.dumps({{"results": results}}, indent=2, sort_keys=True) + "\\n", encoding="utf-8")
(evidence / "environment.json").write_text(
    json.dumps({{"image_variables": [{{"env_var": var, "effective": os.environ.get(var, "")}} for var in vars_]}}, indent=2, sort_keys=True) + "\\n",
    encoding="utf-8",
)
print(f"evidence: {{evidence}}")
if os.environ.get("AH_PREPARED_MATRIX_FIXTURE_FAIL_STEP") == "matrix":
    print("LOG-HYGIENE-INLINE-DUMP-SENTINEL matrix failure payload", file=sys.stderr)
    raise SystemExit(exit_status)
MATRIXPY
"""


write_text(upgrade_matrix_script, matrix_script(UPGRADE_VARS, "matrix-summary.json", 31), executable=True)
write_text(rollback_matrix_script, matrix_script(ROLLBACK_VARS, "rollback-matrix-summary.json", 37), executable=True)


def output_text(output: subprocess.CompletedProcess[str]) -> str:
    return (output.stdout or "") + (output.stderr or "")


def parse_evidence(text: str) -> Path | None:
    matches = re.findall(r"^evidence:\s+(.+)$", text, flags=re.MULTILINE)
    if not matches:
        return None
    return Path(matches[-1].strip())


def run_command_plan_case(name: str, wrapper: Path, env_overrides: dict[str, str], expected_commands: dict[str, str]) -> None:
    stdout_path = evidence_dir / f"{name}.stdout.log"
    stderr_path = evidence_dir / f"{name}.stderr.log"
    namespace = repo_root / "target" / "test-logs" / (
        "native-linux-package-prepared-rollback-matrix"
        if "rollback" in wrapper.name
        else "native-linux-package-prepared-matrix"
    )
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
    require(plan.get("commands") == expected_commands, f"{name}: command plan commands were {plan.get('commands')!r}")
    require(plan.get("default_commands") == expected_commands, f"{name}: command plan defaults were {plan.get('default_commands')!r}")
    for bogus in env_overrides.values():
        require(bogus not in output.stdout, f"{name}: leaked override appeared in command plan output: {bogus}")


def run_case(name: str, wrapper: Path, env_overrides: dict[str, str], expected_status: int, expected_failed_step: str | None) -> None:
    stdout_path = evidence_dir / f"{name}.stdout.log"
    stderr_path = evidence_dir / f"{name}.stderr.log"
    env = os.environ.copy()
    env.update(
        {
            "AH_PREPARED_MATRIX_FIXTURE_ROOT": str(evidence_dir / "nested-fixtures"),
            "AH_PREPARED_MATRIX_FIXTURE_CASE": name,
        }
    )
    env.update(env_overrides)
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
    require("LOG-HYGIENE-INLINE-DUMP-SENTINEL" not in text, f"{name}: failure output dumped full fixture log contents")
    if parsed_evidence is None:
        return
    require(parsed_evidence.is_dir(), f"{name}: reported evidence dir does not exist: {parsed_evidence}")

    summary_name = "prepared-rollback-matrix-summary.json" if "rollback" in wrapper.name else "prepared-matrix-summary.json"
    summary_path = parsed_evidence / summary_name
    record["summary_json"] = str(summary_path)
    require(summary_path.is_file(), f"{name}: missing wrapper summary {summary_name}")
    if not summary_path.is_file():
        return
    summary = read_json(summary_path)
    steps = {step["name"]: step for step in summary.get("steps", [])}
    for step_name in ["prepare", "validate", "nested_matrix"]:
        require(step_name in steps, f"{name}: summary missing step {step_name}")
        if step_name in steps:
            require("log_path" in steps[step_name], f"{name}: step {step_name} missing log_path")
            require("exit_status" in steps[step_name], f"{name}: step {step_name} missing exit_status")
            require("env_file_path" in steps[step_name], f"{name}: step {step_name} missing env_file_path")

    if expected_failed_step is None:
        require(summary.get("status") == "passed", f"{name}: summary status is not passed")
        require(summary.get("matrix_evidence_dir"), f"{name}: success summary missing matrix_evidence_dir")
        require(summary.get("prepare_evidence_dir"), f"{name}: success summary missing prepare_evidence_dir")
        require(summary.get("validation_evidence_dir"), f"{name}: success summary missing validation_evidence_dir")
        require(all(step.get("status") == "passed" for step in steps.values()), f"{name}: not all steps passed")
        require(Path(summary["matrix_evidence_dir"]).is_dir(), f"{name}: nested matrix evidence dir missing")
    else:
        require(summary.get("status") == "failed", f"{name}: summary status is not failed")
        require(summary.get("failed_step") == expected_failed_step, f"{name}: failed_step is {summary.get('failed_step')!r}")
        require(f"failed_step: {expected_failed_step}" in text, f"{name}: host output missing failed_step")
        require(re.search(r"failed_log: .+ \([1-9][0-9]* bytes\)", text), f"{name}: host output missing failed_log byte size")
        require(re.search(r"^log: .+ \([1-9][0-9]* bytes\)", text, flags=re.MULTILINE), f"{name}: host output missing bounded log summaries")
        require(steps.get(expected_failed_step, {}).get("status") == "failed", f"{name}: failed step record is not failed")
        require(steps.get(expected_failed_step, {}).get("nested_evidence_dir"), f"{name}: failed step did not preserve available nested evidence dir")


upgrade_common = {
    "AH_NATIVE_PACKAGE_PREPARED_MATRIX_SELF_TEST": "1",
    "AH_NATIVE_PACKAGE_PREPARED_MATRIX_PREPARE_CMD": str(prepare_script),
    "AH_NATIVE_PACKAGE_PREPARED_MATRIX_VALIDATE_CMD": str(validate_script),
    "AH_NATIVE_PACKAGE_PREPARED_MATRIX_RUN_CMD": str(upgrade_matrix_script),
}
rollback_common = {
    "AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_SELF_TEST": "1",
    "AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_PREPARE_CMD": str(prepare_script),
    "AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_VALIDATE_CMD": str(validate_script),
    "AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_RUN_CMD": str(rollback_matrix_script),
}

run_command_plan_case(
    "upgrade-ignores-leaked-overrides-without-self-test",
    script_dir / "run-linux-native-package-prepared-matrix.sh",
    {
        "AH_NATIVE_PACKAGE_PREPARED_MATRIX_PREPARE_CMD": "/definitely/not/the/prepare-fixture",
        "AH_NATIVE_PACKAGE_PREPARED_MATRIX_VALIDATE_CMD": "/definitely/not/the/validate-fixture",
        "AH_NATIVE_PACKAGE_PREPARED_MATRIX_RUN_CMD": "/definitely/not/the/matrix-fixture",
    },
    {
        "prepare": str(script_dir / "prepare-linux-native-package-base-images.sh"),
        "validate": str(script_dir / "validate-linux-native-package-base-images.sh"),
        "nested_matrix": str(script_dir / "run-linux-native-package-matrix.sh"),
    },
)
run_command_plan_case(
    "rollback-ignores-leaked-overrides-without-self-test",
    script_dir / "run-linux-native-package-prepared-rollback-matrix.sh",
    {
        "AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_PREPARE_CMD": "/definitely/not/the/rollback-prepare-fixture",
        "AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_VALIDATE_CMD": "/definitely/not/the/rollback-validate-fixture",
        "AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_RUN_CMD": "/definitely/not/the/rollback-matrix-fixture",
    },
    {
        "prepare": str(script_dir / "prepare-linux-native-package-base-images.sh"),
        "validate": str(script_dir / "validate-linux-native-package-base-images.sh"),
        "nested_matrix": str(script_dir / "run-linux-native-package-rollback-matrix.sh"),
    },
)
run_case(
    "upgrade-success",
    script_dir / "run-linux-native-package-prepared-matrix.sh",
    upgrade_common,
    0,
    None,
)
run_case(
    "rollback-success",
    script_dir / "run-linux-native-package-prepared-rollback-matrix.sh",
    rollback_common,
    0,
    None,
)
run_case(
    "upgrade-validate-failure",
    script_dir / "run-linux-native-package-prepared-matrix.sh",
    {**upgrade_common, "AH_PREPARED_MATRIX_FIXTURE_FAIL_STEP": "validate"},
    23,
    "validate",
)
run_case(
    "rollback-matrix-failure",
    script_dir / "run-linux-native-package-prepared-rollback-matrix.sh",
    {**rollback_common, "AH_PREPARED_MATRIX_FIXTURE_FAIL_STEP": "matrix"},
    37,
    "nested_matrix",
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
  printf 'native_linux_package_prepared_matrix_evidence_export_test passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
