#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="${AH_PACKAGE_TEST_LOG_HYGIENE_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/package-test-log-hygiene/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
SOURCE_CONTRACTS_JSON="$EVIDENCE_DIR/source-contracts.json"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'package_test_log_hygiene failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  find "$EVIDENCE_DIR" -maxdepth 6 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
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
  need find
  need just
  need python3

  log "package test log hygiene evidence dir: $EVIDENCE_DIR"

  python3 - "$REPO_ROOT" "$EVIDENCE_DIR" "$SOURCE_CONTRACTS_JSON" "$ASSERTIONS_JSON" <<'PY'
import json
import os
import re
import shutil
import stat
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

repo_root = Path(sys.argv[1])
evidence_dir = Path(sys.argv[2])
source_contracts_path = Path(sys.argv[3])
assertions_path = Path(sys.argv[4])


@dataclass(frozen=True)
class SourceScript:
    rel: str
    paired_guest_rel: str | None = None


SOURCE_SCRIPTS = [
    SourceScript("tests/native-linux-package-upgrade/run-deb-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-deb-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-rpm-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-rpm-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-apk-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-apk-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-pacman-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-pacman-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-deb-ai-tools-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-deb-ai-tools-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-rpm-ai-tools-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-rpm-ai-tools-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-apk-ai-tools-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-apk-ai-tools-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-pacman-ai-tools-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-pacman-ai-tools-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-deb-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-deb-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-rpm-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-rpm-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-apk-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-apk-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-pacman-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-pacman-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-deb-ai-tools-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-deb-ai-tools-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-rpm-ai-tools-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-rpm-ai-tools-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-apk-ai-tools-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-apk-ai-tools-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-pacman-ai-tools-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-pacman-ai-tools-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-matrix.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-rollback-matrix.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-matrix.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-prepared-matrix.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-prepared-rollback-matrix.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-prepared-matrix-evidence-export-test.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-raw-matrix-evidence-export-test.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-evidence-gate.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-rollback-evidence-gate.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-evidence-gate.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-evidence-gate-self-test.sh"),
    SourceScript("tests/native-linux-package-upgrade/prepare-linux-native-package-base-images.sh"),
    SourceScript("tests/native-linux-package-upgrade/validate-linux-native-package-base-images.sh"),
    SourceScript("tests/native-linux-package-upgrade/prepare-incus-deb-package-base.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-incus-deb-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-deb-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-incus-deb-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-deb-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/prepare-incus-rpm-package-base.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-incus-rpm-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-rpm-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-incus-rpm-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-rpm-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/prepare-incus-apk-package-base.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-incus-apk-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-apk-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-incus-apk-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-apk-rollback-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/prepare-incus-pacman-package-base.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-incus-pacman-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-pacman-upgrade-driver.sh"),
    SourceScript("tests/native-linux-package-upgrade/run-incus-pacman-rollback-upgrade-test.sh", "tests/native-linux-package-upgrade/guest-pacman-rollback-upgrade-driver.sh"),
    SourceScript("tests/portable-linux-upgrade/run-portable-tarball-upgrade-test.sh", "tests/portable-linux-upgrade/guest-portable-tarball-upgrade-driver.sh"),
    SourceScript("tests/portable-linux-upgrade/run-portable-linux-evidence-gate.sh"),
    SourceScript("tests/appimage-linux-upgrade/run-appimage-upgrade-test.sh", "tests/appimage-linux-upgrade/guest-appimage-upgrade-driver.sh"),
    SourceScript("tests/appimage-linux-upgrade/run-appimage-rollback-upgrade-test.sh", "tests/appimage-linux-upgrade/guest-appimage-rollback-upgrade-driver.sh"),
    SourceScript("tests/prepared-guest-leases/run-prepared-guest-lease-test.sh"),
    SourceScript("tests/prepared-guest-leases/run-prepared-guest-lease-maintenance-test.sh"),
    SourceScript("tests/prepared-guest-capabilities/run-prepared-guest-capabilities-test.sh"),
    SourceScript("tests/prepared-docker-guests/run-prepared-docker-guest-lifecycle-test.sh"),
    SourceScript("tests/prepared-incus-guests/run-prepared-incus-guest-lifecycle-test.sh"),
    SourceScript("tests/prepared-incus-guests/prepare-prepared-incus-snapshot.sh"),
    SourceScript("tests/prepared-incus-guests/validate-prepared-incus-snapshot.sh"),
    SourceScript("tests/package-activation-gate/run-linux-package-activation-gate.sh"),
    SourceScript("tests/package-release-gate/run-package-activation-release-gate.sh"),
]

REAL_TARGETS = [
    {
        "target": "test-linux-package-activation-gate-self-test",
        "success_line": "linux_package_activation_gate_self_test passed",
        "expected_files": [
            "release-good.log",
            "release-missing.log",
            "release-missing-post-takeover.log",
            "release-env-post-takeover.log",
            "release-failing.log",
            "release-failing-post-takeover.log",
            "release-malformed.log",
            "release-malformed-post-takeover.log",
            "release-stale.log",
            "release-stale-post-takeover.log",
            "release-unavailable.log",
            "release-wrong-producer.log",
            "release-wrong-post-takeover-producer.log",
            "developer-unavailable.log",
            "developer-capabilities.json",
        ],
        "json_checks": [],
    },
    {
        "target": "test-prepared-guest-lease-maintenance",
        "success_line": "prepared_guest_lease_maintenance_test passed",
        "expected_files": ["assertions.json"],
        "json_checks": [{"path": "assertions.json", "status_key": "status", "status_value": "passed"}],
    },
    {
        "target": "test-package-activation-release-gate-self-test",
        "success_line": "package_activation_release_gate_self_test passed",
        "expected_files": [
            "self-test-summary.json",
            "release-complete.log",
            "release-missing-family.log",
            "release-linux-only.log",
            "release-malformed.log",
            "release-failing.log",
            "release-stale.log",
            "release-non-release.log",
            "release-local-simulator.log",
            "release-wrong-family.log",
            "release-wrong-producer.log",
            "release-missing-rollback-coverage.log",
            "release-failing-rollback-coverage.log",
            "release-missing-post-takeover-rollback-coverage.log",
            "release-failing-post-takeover-rollback-coverage.log",
            "release-docker-in-place.log",
        ],
        "json_checks": [{"path": "self-test-summary.json", "status_key": "status", "status_value": "passed"}],
    },
    {
        "target": "test-native-linux-package-prepared-matrix-evidence-export",
        "success_line": "native_linux_package_prepared_matrix_evidence_export_test passed",
        "expected_files": ["assertions.json"],
        "json_checks": [{"path": "assertions.json", "status_key": "status", "status_value": "passed"}],
    },
    {
        "target": "test-native-linux-package-raw-matrix-evidence-export",
        "success_line": "native_linux_package_raw_matrix_evidence_export_test passed",
        "expected_files": ["assertions.json"],
        "json_checks": [{"path": "assertions.json", "status_key": "status", "status_value": "passed"}],
    },
    {
        "target": "test-native-linux-package-post-takeover-rollback-evidence-gate-self-test",
        "success_line": "native_linux_package_post_takeover_rollback_evidence_gate_self_test passed",
        "expected_files": ["assertions.json"],
        "json_checks": [{"path": "assertions.json", "status_key": "status", "status_value": "passed"}],
    },
]

SLOW_TARGETS_NOT_RUN = [
    "test-native-linux-package-upgrade-matrix",
    "test-native-linux-package-rollback-matrix",
    "test-native-linux-package-post-takeover-rollback-matrix",
    "test-native-linux-deb-post-takeover-rollback-upgrade",
    "test-native-linux-deb-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-rpm-post-takeover-rollback-upgrade",
    "test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-apk-post-takeover-rollback-upgrade",
    "test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-pacman-post-takeover-rollback-upgrade",
    "test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-package-base-images",
    "test-native-linux-package-prepared-matrix",
    "test-native-linux-package-prepared-rollback-matrix",
    "test-native-linux-package-evidence-gate",
    "test-native-linux-package-rollback-evidence-gate",
    "test-native-linux-package-post-takeover-rollback-evidence-gate",
    "test-portable-linux-evidence-gate",
    "test-appimage-linux-upgrade",
    "test-appimage-linux-rollback-upgrade",
    "test-prepared-docker-guest-lifecycle",
    "test-prepared-incus-guest-lifecycle",
    "test-prepared-incus-snapshot-recipe",
    "test-incus-deb-package-base",
    "test-incus-native-linux-deb-upgrade",
    "test-incus-native-linux-deb-rollback-upgrade",
    "test-incus-native-linux-deb-post-takeover-rollback-upgrade",
    "test-incus-rpm-package-base",
    "test-incus-native-linux-rpm-upgrade",
    "test-incus-native-linux-rpm-rollback-upgrade",
    "test-incus-native-linux-rpm-post-takeover-rollback-upgrade",
    "test-incus-apk-package-base",
    "test-incus-native-linux-apk-upgrade",
    "test-incus-native-linux-apk-rollback-upgrade",
    "test-incus-native-linux-apk-post-takeover-rollback-upgrade",
    "test-incus-pacman-package-base",
    "test-incus-native-linux-pacman-upgrade",
    "test-incus-native-linux-pacman-rollback-upgrade",
    "test-incus-native-linux-pacman-post-takeover-rollback-upgrade",
    "test-package-activation-release-gate",
]

MACHINE_JSON_PATTERNS = [
    "SUMMARY_JSON",
    "ASSERTIONS_JSON",
    "assertions.json",
    "summary.json",
    "-summary.json",
    "gate-summary.json",
    "images.json",
    "prepare-record.json",
    "validation-summary.json",
    "prepared-guest-capabilities-summary.json",
    "json.dump",
    "jsonl",
]

failures: list[str] = []
source_records: list[dict[str, Any]] = []
fixture_records: dict[str, Any] = {}
real_target_records: list[dict[str, Any]] = []


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def require(condition: bool, message: str) -> None:
    if not condition:
        failures.append(message)


def run_id_contract(text: str) -> bool:
    return re.search(
        r"(?:run_id|validation_run_id)=.*date -u \+%Y%m%dT%H%M%SZ.*-\$\$",
        text,
        re.DOTALL,
    ) is not None


def evidence_namespace(text: str) -> str | None:
    match = re.search(
        r"target/test-logs/([A-Za-z0-9_.-]+)/\$(?:\{)?(?:run_id|validation_run_id)(?:\})?",
        text,
    )
    if match:
        return match.group(1)
    match = re.search(r"target/test-logs/([A-Za-z0-9_.-]+)/", text)
    if match:
        return match.group(1)
    return None


def has_failure_trap(text: str) -> bool:
    return re.search(r"trap\s+['\"]?(?:failure_report|on_exit)\b[^'\"]*EXIT", text) is not None


def has_failure_evidence_line(text: str) -> bool:
    return re.search(r"printf\s+'evidence:\s*%s\\n'", text) is not None


def has_log_size_report(text: str) -> bool:
    return (
        re.search(r"find\s+\"?\$EVIDENCE_DIR\"?.*-printf\s+'log: %p \(%s bytes\)\\n'", text, re.DOTALL)
        is not None
        or "wc -c <" in text
    )


def success_region(text: str) -> str:
    index = text.rfind("trap - EXIT")
    if index == -1:
        return ""
    return text[index:]


def has_compact_success(text: str) -> bool:
    region = success_region(text)
    if not region:
        return False
    has_status = re.search(r"printf\s+'[^']*(?:passed|prepared)[^']*\\n'", region) is not None
    has_evidence = re.search(r"printf\s+'evidence:\s*%s\\n'\s+\"?\$EVIDENCE_DIR", region) is not None
    printf_count = len(re.findall(r"\bprintf\s+'", region))
    forbidden_dump = re.search(r"\b(?:cat|tail|sed)\s+[^>\n]*\.(?:log|json|jsonl)\b", region) is not None
    return has_status and has_evidence and printf_count <= 6 and not forbidden_dump


def machine_json_source(script: SourceScript, text: str) -> tuple[bool, str | None]:
    for pattern in MACHINE_JSON_PATTERNS:
        if pattern in text:
            return True, "direct"
    if script.paired_guest_rel is None:
        return False, None
    guest_path = repo_root / script.paired_guest_rel
    if not guest_path.is_file():
        return False, "missing-paired-guest"
    guest_text = guest_path.read_text(encoding="utf-8")
    if Path(script.paired_guest_rel).name not in text:
        return False, "paired-guest-not-referenced"
    if "assertions.json" in guest_text and "$EVIDENCE_DIR" in guest_text:
        return True, script.paired_guest_rel
    return False, "paired-guest-without-assertions"


def validate_source_contracts() -> None:
    namespace_records: dict[str, list[dict[str, Any]]] = {}
    justfile_text = (repo_root / "Justfile").read_text(encoding="utf-8")

    for script in SOURCE_SCRIPTS:
        path = repo_root / script.rel
        record: dict[str, Any] = {
            "script": script.rel,
            "paired_guest_script": script.paired_guest_rel,
            "checks": {},
            "status": "failed",
        }
        source_records.append(record)
        if not path.is_file():
            record["checks"]["exists"] = False
            require(False, f"{script.rel}: missing scoped harness script")
            continue
        record["checks"]["exists"] = True
        text = path.read_text(encoding="utf-8")
        syntax = subprocess.run(["bash", "-n", str(path)], text=True, capture_output=True, check=False)
        record["checks"]["bash_n"] = syntax.returncode == 0
        if syntax.returncode != 0:
            record["bash_n_stderr"] = syntax.stderr
        namespace = evidence_namespace(text)
        record["evidence_namespace"] = namespace
        if namespace is not None:
            namespace_records.setdefault(namespace, []).append(record)
        checks = {
            "target_test_logs_run_dir": (namespace is not None and "/$run_id" in text)
            or "/$validation_run_id" in text,
            "utc_pid_run_id": run_id_contract(text),
            "failure_trap_or_equivalent": has_failure_trap(text),
            "failure_prints_evidence_line": has_failure_evidence_line(text),
            "failure_prints_log_paths_with_byte_sizes": has_log_size_report(text),
            "compact_success_output_points_at_evidence": has_compact_success(text),
        }
        machine_json_ok, machine_json_source_value = machine_json_source(script, text)
        checks["machine_readable_summary_or_assertions"] = machine_json_ok
        record["machine_readable_source"] = machine_json_source_value
        record["checks"].update(checks)

    for namespace, records in namespace_records.items():
        unique_namespace = len(records) == 1
        for record in records:
            record["checks"]["unique_evidence_namespace"] = unique_namespace
        if not unique_namespace:
            scripts = ", ".join(record["script"] for record in records)
            require(False, f"target/test-logs/{namespace}: evidence namespace is reused by {scripts}")

    for record in source_records:
        failed_checks = [name for name, passed in record["checks"].items() if passed is not True]
        if failed_checks:
            for check in failed_checks:
                require(False, f"{record['script']}: source contract check failed: {check}")
        else:
            record["status"] = "passed"

    slow_target_records = [
        {
            "target": target,
            "declared_in_justfile": re.search(
                rf"^{re.escape(target)}(?:\s|:)", justfile_text, re.MULTILINE
            )
            is not None,
        }
        for target in SLOW_TARGETS_NOT_RUN
    ]
    for target in SLOW_TARGETS_NOT_RUN:
        require(
            re.search(rf"^{re.escape(target)}(?:\s|:)", justfile_text, re.MULTILINE) is not None,
            f"{target}: slow target is not declared in Justfile",
        )
    payload = {
        "status": "passed"
        if not any(record["status"] != "passed" for record in source_records)
        and all(record["declared_in_justfile"] for record in slow_target_records)
        else "failed",
        "script_count": len(source_records),
        "slow_targets_not_run": slow_target_records,
        "scripts": source_records,
    }
    write_json(source_contracts_path, payload)


def make_fixture_script(path: Path) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        """#!/usr/bin/env bash
set -euo pipefail

mode=$1
EVIDENCE_DIR=$2
HOST_LOG="$EVIDENCE_DIR/host.log"
SUMMARY_JSON="$EVIDENCE_DIR/summary.json"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"
LARGE_MARKER="LOG-HYGIENE-INLINE-DUMP-SENTINEL"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi
  printf 'fixture_log_hygiene failed\\n' >&2
  printf 'evidence: %s\\n' "$EVIDENCE_DIR" >&2
  find "$EVIDENCE_DIR" -maxdepth 2 -type f -printf 'log: %p (%s bytes)\\n' 2>/dev/null | sort >&2 || true
}
trap failure_report EXIT

{
  printf 'full log line 1\\n'
  for _ in $(seq 1 120); do
    printf '%s controlled verbose payload that must stay in the log file\\n' "$LARGE_MARKER"
  done
} >>"$HOST_LOG"

cat >"$SUMMARY_JSON" <<JSON
{"status":"passed","evidence_dir":"$EVIDENCE_DIR","host_log":"$HOST_LOG"}
JSON
cat >"$ASSERTIONS_JSON" <<JSON
{"status":"passed","full_logs_written":true,"concise_output":true}
JSON

if [ "$mode" = "fail" ]; then
  printf '{"status":"failed","full_logs_written":true,"concise_output":true}\\n' >"$ASSERTIONS_JSON"
  exit 7
fi

trap - EXIT
printf 'fixture_log_hygiene passed\\n'
printf 'evidence: %s\\n' "$EVIDENCE_DIR"
""",
        encoding="utf-8",
    )
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def output_text(output: subprocess.CompletedProcess[str]) -> str:
    return (output.stdout or "") + (output.stderr or "")


def nonempty_line_count(text: str) -> int:
    return len([line for line in text.splitlines() if line.strip()])


def parse_evidence_from_output(text: str) -> Path | None:
    matches = re.findall(r"^evidence:\s+(.+)$", text, flags=re.MULTILINE)
    if not matches:
        return None
    return Path(matches[-1].strip())


def validate_fixture_runtime() -> None:
    fixture_root = evidence_dir / "runtime-fixtures"
    fixture_script = fixture_root / "fixture-log-hygiene.sh"
    make_fixture_script(fixture_script)

    success_dir = fixture_root / "passing-evidence"
    success = subprocess.run(
        [str(fixture_script), "pass", str(success_dir)],
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=False,
    )
    (fixture_root / "passing.stdout.log").write_text(success.stdout, encoding="utf-8")
    (fixture_root / "passing.stderr.log").write_text(success.stderr, encoding="utf-8")
    success_text = output_text(success)
    require(success.returncode == 0, f"runtime fixture success returned {success.returncode}")
    require(nonempty_line_count(success_text) <= 4, "runtime fixture success output is not compact")
    require("evidence: " in success_text, "runtime fixture success output is missing evidence line")
    require(success_dir.is_dir(), "runtime fixture success evidence directory missing")

    failing_dir = fixture_root / "failing-evidence"
    failing = subprocess.run(
        [str(fixture_script), "fail", str(failing_dir)],
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=False,
    )
    (fixture_root / "failing.stdout.log").write_text(failing.stdout, encoding="utf-8")
    (fixture_root / "failing.stderr.log").write_text(failing.stderr, encoding="utf-8")
    failing_text = output_text(failing)
    require(failing.returncode == 7, f"runtime fixture failure returned {failing.returncode}, expected 7")
    require("evidence: " in failing_text, "runtime fixture failure output is missing evidence line")
    require(re.search(r"log: .+ \([1-9][0-9]* bytes\)", failing_text) is not None, "runtime fixture failure output is missing log byte sizes")
    require("LOG-HYGIENE-INLINE-DUMP-SENTINEL" not in failing_text, "runtime fixture failure dumped full log contents inline")
    require(nonempty_line_count(failing_text) <= 12, "runtime fixture failure output is not concise")
    for rel in ["host.log", "summary.json", "assertions.json"]:
        require((failing_dir / rel).is_file(), f"runtime fixture missing evidence file {rel}")
    assertions = read_json(failing_dir / "assertions.json")
    require(assertions.get("status") == "failed", "runtime fixture failure assertions did not record failed status")

    fixture_records.update(
        {
            "passing": {
                "status": success.returncode,
                "evidence_dir": str(success_dir),
                "output_lines": nonempty_line_count(success_text),
            },
            "failing": {
                "status": failing.returncode,
                "evidence_dir": str(failing_dir),
                "output_lines": nonempty_line_count(failing_text),
            },
        }
    )


def validate_real_target_output(target: dict[str, Any]) -> None:
    name = str(target["target"])
    log_stem = name.replace("/", "_")
    stdout_path = evidence_dir / f"{log_stem}.stdout.log"
    stderr_path = evidence_dir / f"{log_stem}.stderr.log"
    output = subprocess.run(
        ["just", name],
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=False,
        env=os.environ.copy(),
    )
    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    text = output_text(output)
    target_record: dict[str, Any] = {
        "target": name,
        "status": output.returncode,
        "stdout_log": str(stdout_path),
        "stderr_log": str(stderr_path),
        "output_bytes": len(text.encode("utf-8")),
        "output_lines": nonempty_line_count(text),
        "evidence_dir": None,
    }
    real_target_records.append(target_record)

    require(output.returncode == 0, f"{name}: target returned {output.returncode}")
    require(target["success_line"] in text, f"{name}: output missing success line {target['success_line']!r}")
    require(target_record["output_lines"] <= 10, f"{name}: success output has too many lines: {target_record['output_lines']}")
    require(target_record["output_bytes"] <= 4096, f"{name}: success output is too large: {target_record['output_bytes']} bytes")
    require(not re.search(r"^log: ", text, re.MULTILINE), f"{name}: success output printed log-size failure summary")

    parsed_evidence = parse_evidence_from_output(text)
    require(parsed_evidence is not None, f"{name}: output missing evidence path")
    if parsed_evidence is None:
        return
    target_record["evidence_dir"] = str(parsed_evidence)
    require(parsed_evidence.is_dir(), f"{name}: reported evidence dir does not exist: {parsed_evidence}")
    require("target/test-logs" in str(parsed_evidence), f"{name}: evidence dir is outside target/test-logs: {parsed_evidence}")

    for rel in target["expected_files"]:
        require((parsed_evidence / rel).is_file(), f"{name}: missing expected evidence file {rel}")

    if name == "test-linux-package-activation-gate-self-test":
        fixture_jsons = list((parsed_evidence / "cases" / "good").glob("**/*.json"))
        require(len(fixture_jsons) >= 8, f"{name}: expected fixture JSON evidence, found {len(fixture_jsons)}")

    if name == "test-package-activation-release-gate-self-test":
        fixture_jsons = list((parsed_evidence / "cases" / "release-complete").glob("**/*.json"))
        require(len(fixture_jsons) >= 13, f"{name}: expected full release fixture JSON evidence, found {len(fixture_jsons)}")

    for check in target.get("json_checks", []):
        payload = read_json(parsed_evidence / check["path"])
        require(
            payload.get(check["status_key"]) == check["status_value"],
            f"{name}: {check['path']} has {check['status_key']}={payload.get(check['status_key'])!r}",
        )


def validate_real_targets() -> None:
    for target in REAL_TARGETS:
        validate_real_target_output(target)


def write_assertions() -> None:
    source_passed = source_records and all(record.get("status") == "passed" for record in source_records)
    fixture_passed = bool(fixture_records)
    real_targets_passed = len(real_target_records) == len(REAL_TARGETS) and all(record["status"] == 0 for record in real_target_records)
    payload = {
        "status": "failed" if failures else "passed",
        "evidence_dir": str(evidence_dir),
        "source_contracts": {
            "status": "passed" if source_passed else "failed",
            "script_count": len(source_records),
            "summary": str(source_contracts_path),
        },
        "runtime_fixtures": fixture_records,
        "real_lightweight_targets": real_target_records,
        "slow_targets_not_run": SLOW_TARGETS_NOT_RUN,
        "checks": {
            "source_contracts_passed": source_passed,
            "runtime_fixtures_passed": fixture_passed,
            "real_lightweight_targets_passed": real_targets_passed,
            "no_slow_targets_run": True,
        },
        "failures": failures,
    }
    write_json(assertions_path, payload)


try:
    validate_source_contracts()
    validate_fixture_runtime()
    validate_real_targets()
except BaseException as exc:
    failures.append(f"unexpected gate error: {exc}")
finally:
    write_assertions()

if failures:
    print("package_test_log_hygiene validation failed", file=sys.stderr)
    for failure in failures[:30]:
        print(f"failure: {failure}", file=sys.stderr)
    if len(failures) > 30:
        print(f"failure: ... {len(failures) - 30} more", file=sys.stderr)
    raise SystemExit(1)
PY

  trap - EXIT
  printf 'package_test_log_hygiene passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
  printf 'real_targets: test-linux-package-activation-gate-self-test,test-prepared-guest-lease-maintenance,test-package-activation-release-gate-self-test,test-native-linux-package-prepared-matrix-evidence-export,test-native-linux-package-raw-matrix-evidence-export,test-native-linux-package-post-takeover-rollback-evidence-gate-self-test\n'
}

main "$@"
