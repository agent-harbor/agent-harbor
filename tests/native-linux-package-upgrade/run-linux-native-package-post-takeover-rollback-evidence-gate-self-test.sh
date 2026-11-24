#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="${AH_NATIVE_PACKAGE_POST_TAKEOVER_ROLLBACK_GATE_SELF_TEST_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-post-takeover-rollback-evidence-gate-self-test/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'native_linux_package_post_takeover_rollback_evidence_gate_self_test failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  find "$EVIDENCE_DIR" -maxdepth 6 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort | sed -n '1,60p' >&2 || true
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

  log "post-takeover rollback evidence gate self-test dir: $EVIDENCE_DIR"

  python3 - "$REPO_ROOT" "$EVIDENCE_DIR" "$ASSERTIONS_JSON" <<'PY'
import json
import os
import re
import shutil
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

TARGETS = [
    "test-native-linux-deb-post-takeover-rollback-upgrade",
    "test-native-linux-rpm-post-takeover-rollback-upgrade",
    "test-native-linux-apk-post-takeover-rollback-upgrade",
    "test-native-linux-pacman-post-takeover-rollback-upgrade",
    "test-native-linux-deb-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade",
]
FAMILY_BY_TARGET = {
    TARGETS[0]: "deb",
    TARGETS[1]: "rpm",
    TARGETS[2]: "apk",
    TARGETS[3]: "pacman",
    TARGETS[4]: "deb",
    TARGETS[5]: "rpm",
    TARGETS[6]: "apk",
    TARGETS[7]: "pacman",
}
AI_TOOLS_TARGETS = set(TARGETS[4:])
SENTINEL = "POST-TAKEOVER-ROLLBACK-MATRIX-INLINE-DUMP-SENTINEL"
SUMMARY_NAME = "post-takeover-rollback-matrix-summary.json"
VERSION_N = "0.0.100"
VERSION_N_PLUS_ONE = "0.0.101"
OLD_ROOT = f"/var/lib/agent-harbor/versions/{VERSION_N}"
NEW_ROOT = f"/var/lib/agent-harbor/versions/{VERSION_N_PLUS_ONE}"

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


def output_text(output: subprocess.CompletedProcess[str]) -> str:
    return (output.stdout or "") + (output.stderr or "")


def parse_evidence(text: str) -> Path | None:
    matches = re.findall(r"^evidence:\s+(.+)$", text, flags=re.MULTILINE)
    if not matches:
        return None
    return Path(matches[-1].strip())


def log_pair(root: Path, label: str) -> None:
    write_text(root / f"{label}.stdout.log", f"{label} stdout\n")
    write_text(root / f"{label}.stderr.log", "")


def current_json(root: str) -> dict[str, Any]:
    version = root.rsplit("/", 1)[-1]
    return {"root": root, "source": {"activation_store_version": {"version": version}}}


def base_assertions(family: str, ai_tools: bool = False) -> dict[str, Any]:
    package_assertions = {
        "deb": {
            "deb_rollback_upgrade_used_apt_for_faulted_attempt": True,
            "deb_rollback_upgrade_used_dpkg_configure_for_repair": True,
            "faulted_apt_status": 1,
            "dpkg_configure_retry_succeeded": True,
            "current_metadata_advanced_to_n_plus_one_after_retry": True,
            "daemon_handoff_observed_after_retry": True,
            "old_runner_survived_faulted_apt_upgrade": True,
            "old_n_runners_survived_retry": True,
        },
        "rpm": {
            "rpm_rollback_upgrade_used_dnf_for_faulted_attempt": True,
            "rpm_rollback_upgrade_used_rpm_replacepkgs_for_repair": True,
            "faulted_dnf_status": 1,
            "rpm_recorded_n_plus_one_after_fault": True,
            "scriptlet_failure_evidence_recorded": True,
            "rpm_replacepkgs_repair_succeeded": True,
            "current_metadata_advanced_to_n_plus_one_after_repair": True,
            "daemon_handoff_observed_after_repair": True,
            "old_runner_survived_faulted_dnf_upgrade": True,
            "old_n_runners_survived_repair": True,
        },
        "apk": {
            "apk_rollback_upgrade_used_apk_add_for_faulted_attempt": True,
            "apk_rollback_upgrade_used_apk_fix_reinstall_for_repair": True,
            "faulted_apk_status": 1,
            "apk_scriptlet_preserved_ah_daemon_upgrade_fault": False,
            "apk_scriptlet_preserved_ah_daemon_activation_fault": False,
            "apk_scriptlet_environment_probe_recorded": True,
            "fault_injection_route": "activation-store-current-directory-publication-failure",
            "apk_recorded_n_plus_one_after_fault": True,
            "scriptlet_failure_evidence_recorded": True,
            "current_pointer_directory_fault_created": True,
            "current_pointer_directory_fault_cleared_before_repair": True,
            "apk_fix_reinstall_repair_succeeded": True,
            "current_metadata_advanced_to_n_plus_one_after_repair": True,
            "daemon_handoff_observed_after_repair": True,
            "old_runner_survived_faulted_apk_upgrade": True,
            "old_n_runners_survived_repair": True,
        },
        "pacman": {
            "pacman_rollback_upgrade_used_pacman_u_for_faulted_attempt": True,
            "pacman_rollback_upgrade_used_pacman_u_reinstall_for_repair": True,
            "pacman_scriptlet_preserved_ah_daemon_upgrade_fault": True,
            "pacman_scriptlet_preserved_ah_daemon_activation_fault": True,
            "pacman_scriptlet_environment_probe_recorded": True,
            "faulted_pacman_status": 0,
            "pacman_recorded_n_plus_one_after_fault": True,
            "scriptlet_failure_evidence_recorded": True,
            "pacman_reinstall_repair_succeeded": True,
            "current_metadata_advanced_to_n_plus_one_after_repair": True,
            "daemon_handoff_observed_after_repair": True,
            "old_runner_survived_faulted_pacman_upgrade": True,
            "old_n_runners_survived_repair": True,
        },
    }[family]
    if ai_tools:
        package_assertions = {
            "deb": {
                "deb_ai_tools_rollback_upgrade_used_apt_for_faulted_attempt": True,
                "deb_ai_tools_rollback_upgrade_used_dpkg_configure_for_repair": True,
                "faulted_apt_status": 1,
                "dpkg_configure_retry_succeeded": True,
                "current_metadata_advanced_to_n_plus_one_after_retry": True,
                "daemon_handoff_observed_after_retry": True,
                "old_codex_survived_faulted_apt_upgrade": True,
                "old_ai_tool_runner_survived_faulted_apt_upgrade": True,
                "old_n_ai_tool_runners_survived_retry": True,
            },
            "rpm": {
                "rpm_ai_tools_rollback_upgrade_used_dnf_for_faulted_attempt": True,
                "rpm_ai_tools_rollback_upgrade_used_rpm_replacepkgs_for_repair": True,
                "faulted_dnf_status": 1,
                "rpm_recorded_n_plus_one_after_fault": True,
                "scriptlet_failure_evidence_recorded": True,
                "rpm_replacepkgs_repair_succeeded": True,
                "current_metadata_advanced_to_n_plus_one_after_repair": True,
                "daemon_handoff_observed_after_repair": True,
                "old_codex_survived_faulted_dnf_upgrade": True,
                "old_ai_tool_runner_survived_faulted_dnf_upgrade": True,
                "old_n_ai_tool_runners_survived_repair": True,
            },
            "apk": {
                "apk_ai_tools_rollback_upgrade_used_apk_add_for_faulted_attempt": True,
                "apk_ai_tools_rollback_upgrade_used_apk_fix_reinstall_for_repair": True,
                "faulted_apk_status": 1,
                "apk_scriptlet_preserved_ah_daemon_upgrade_fault": False,
                "apk_scriptlet_preserved_ah_daemon_activation_fault": False,
                "apk_scriptlet_environment_probe_recorded": True,
                "fault_injection_route": "activation-store-current-directory-publication-failure",
                "apk_recorded_n_plus_one_after_fault": True,
                "scriptlet_failure_evidence_recorded": True,
                "current_pointer_directory_fault_created": True,
                "current_pointer_directory_fault_cleared_before_repair": True,
                "apk_fix_reinstall_repair_succeeded": True,
                "current_metadata_advanced_to_n_plus_one_after_repair": True,
                "daemon_handoff_observed_after_repair": True,
                "old_codex_survived_faulted_apk_upgrade": True,
                "old_ai_tool_runner_survived_faulted_apk_upgrade": True,
                "old_n_ai_tool_runners_survived_repair": True,
            },
            "pacman": {
                "pacman_ai_tools_rollback_upgrade_used_pacman_u_for_faulted_attempt": True,
                "pacman_ai_tools_rollback_upgrade_used_pacman_u_reinstall_for_repair": True,
                "pacman_scriptlet_preserved_ah_daemon_upgrade_fault": True,
                "pacman_scriptlet_preserved_ah_daemon_activation_fault": True,
                "pacman_scriptlet_environment_probe_recorded": True,
                "faulted_pacman_status": 0,
                "pacman_recorded_n_plus_one_after_fault": True,
                "scriptlet_failure_evidence_recorded": True,
                "pacman_reinstall_repair_succeeded": True,
                "current_metadata_advanced_to_n_plus_one_after_repair": True,
                "daemon_handoff_observed_after_repair": True,
                "old_codex_survived_faulted_pacman_upgrade": True,
                "old_ai_tool_runner_survived_faulted_pacman_upgrade": True,
                "old_n_ai_tool_runners_survived_repair": True,
            },
        }[family]
    common = {
        "version_n": VERSION_N,
        "version_n_plus_one": VERSION_N_PLUS_ONE,
        "fault": "after-successor-before-publication",
        "fault_mode": "after-successor-before-publication",
        "current_metadata_stayed_on_n_after_fault": True,
        "daemon_pid_before": 101,
        "daemon_pid_after_fault": 202,
        "daemon_pid_after": 303,
        "daemon_pid_unchanged_after_fault": False,
        "daemon_version_n_after_fault": True,
        "post_takeover_fault_restored_daemon_from_new_n_process": True,
        "post_takeover_fault_logs_reported_takeover_and_rollback_success": True,
        "post_failure_runner_payload_root": OLD_ROOT,
        "new_runner_payload_root": NEW_ROOT,
        "cleanup_removed_old_after_runners_exit": True,
    }
    if ai_tools:
        common.update(
            {
                "ai_tool_payloads_are_deterministic_shell_fixtures": True,
                "n_plus_one_activation_root_contains_ai_tools": True,
                "post_failure_direct_codex_payload_root": OLD_ROOT,
                "new_direct_codex_payload_root": NEW_ROOT,
                "cleanup_refused_live_old_ai_tool_runners": True,
            }
        )
    else:
        common["cleanup_refused_live_old_runners"] = True
    common.update(package_assertions)
    return common


def write_common_proof(root: Path, family: str, ai_tools: bool = False) -> None:
    for rel in ["host.log", "docker.log", "packages.txt", "build-portable-binaries.log", "cleanup-refusal.status"]:
        write_text(root / rel, f"{rel}\n")
    write_text(root / "versions.txt", f"version_n={VERSION_N}\nversion_n_plus_one={VERSION_N_PLUS_ONE}\nfault_mode=after-successor-before-publication\n")
    for label in ["cleanup-refusal", "cleanup-success"]:
        log_pair(root, label)
    # agent-harbor depends on both components at its own version, so
    # every harness builds the three (BPP-M2p, PKG-AREQ10).
    packages = ["agent-harbor-fs", "agent-harbor-ai-tools", "agent-harbor"]
    for package in packages:
        for version in [VERSION_N, VERSION_N_PLUS_ONE]:
            write_text(root / f"build-{package}-{version}.log", f"build {package} {version}\n")
            write_text(root / f"{package}-{version}.nfpm.yaml", f"name: {package}\nversion: {version}\n")
    for label, current_root in [
        ("after-install-n", OLD_ROOT),
        ("after-failed-upgrade", OLD_ROOT),
        ("after-repair", NEW_ROOT),
        ("final-pass", NEW_ROOT),
    ]:
        write_json(root / f"current-{label}.json", current_json(current_root))
        write_text(root / f"activation-store-{label}.tree", f"{current_root}\n/var/lib/agent-harbor/live-references/example.json\n")
    for label in ["after-failed-upgrade", "after-repair", "final-pass"]:
        write_json(root / f"live-references-{label}" / "runner.json", {"kind": "runner", "runtime_root": {"root": OLD_ROOT if label == "after-failed-upgrade" else NEW_ROOT}})
    write_text(root / ("daemon-before-failed-upgrade.proc-exe.txt" if ai_tools else "daemon-before-upgrade.proc-exe.txt"), f"{OLD_ROOT}/bin/ah\n")
    write_text(root / "daemon-after-post-takeover-fault.proc-exe.txt", f"{OLD_ROOT}/bin/ah\n")
    write_text(root / "daemon-after-repair.proc-exe.txt", f"{NEW_ROOT}/bin/ah\n")
    write_text(root / "daemon-after-post-takeover-fault.txt", "original_n_pid=101\nrestored_pid=202\nrestored_version=0.0.100\n")
    write_json(root / "daemon-after-failed-upgrade.pid.json", {"pid": 202, "version": VERSION_N})
    write_json(root / "daemon-after-repair.pid.json", {"pid": 303, "version": VERSION_N_PLUS_ONE})
    write_json(root / "daemon-final-pass.pid.json", {"pid": 303, "version": VERSION_N_PLUS_ONE})
    if ai_tools:
        for label in ["old", "post-failure", "new"]:
            write_text(root / f"{label}-ai-tool-runner.ahr", f"{label} output\n")
            log_pair(root, f"{label}-ai-tool-runner")
        write_json(root / "old-ai-tool-runner.manifest.json", {"payload_root": OLD_ROOT})
        write_json(root / "post-failure-ai-tool-runner.manifest.json", {"payload_root": OLD_ROOT})
        write_json(root / "new-ai-tool-runner.manifest.json", {"payload_root": NEW_ROOT})
        for label in [
            "old-ai-tool-runner-before-failed-upgrade",
            "old-ai-tool-runner-after-failed-upgrade",
            "old-ai-tool-runner-after-repair",
            "post-failure-ai-tool-runner-before-repair",
            "post-failure-ai-tool-runner-after-repair",
        ]:
            write_text(root / f"{label}.proc-exe.txt", f"{OLD_ROOT}/bin/ah\n")
        write_text(root / "new-ai-tool-runner-after-repair.proc-exe.txt", f"{NEW_ROOT}/bin/ah\n")
        write_text(root / "old-codex.ready", f"tool=codex\nversion={VERSION_N}\nruntime_root={OLD_ROOT}\n")
        write_text(root / "post-failure-codex.ready", f"tool=codex\nversion={VERSION_N}\nruntime_root={OLD_ROOT}\n")
        write_text(root / "new-codex.ready", f"tool=codex\nversion={VERSION_N_PLUS_ONE}\nruntime_root={NEW_ROOT}\n")
        for label in [
            "old-codex-before-failed-upgrade",
            "old-codex-after-failed-upgrade",
            "old-codex-after-repair",
            "post-failure-codex-before-repair",
            "post-failure-codex-after-repair",
        ]:
            write_text(root / f"{label}.cmdline.txt", f"{OLD_ROOT}/bin/codex\n")
        write_text(root / "new-codex-after-repair.cmdline.txt", f"{NEW_ROOT}/bin/codex\n")
        for label, runtime_root in [
            ("codex-direct-n", OLD_ROOT),
            ("codex-direct-after-failed-upgrade", OLD_ROOT),
            ("codex-direct-after-repair", NEW_ROOT),
        ]:
            write_text(root / f"{label}.stdout.log", f"tool=codex\nruntime_root={runtime_root}\n")
            write_text(root / f"{label}.stderr.log", "")
    else:
        for label in ["old", "post-failure", "new"]:
            write_text(root / f"{label}.ahr", f"{label} output\n")
            log_pair(root, f"{label}-runner")
        write_json(root / "old-runner.manifest.json", {"payload_root": OLD_ROOT})
        write_json(root / "post-failure-runner.manifest.json", {"payload_root": OLD_ROOT})
        write_json(root / "new-runner.manifest.json", {"payload_root": NEW_ROOT})
        for label in [
            "old-runner-before-failed-upgrade",
            "old-runner-after-failed-upgrade",
            "old-runner-after-repair",
            "post-failure-runner-before-repair",
            "post-failure-runner-after-repair",
        ]:
            write_text(root / f"{label}.proc-exe.txt", f"{OLD_ROOT}/bin/ah\n")
        write_text(root / "new-runner-after-repair.proc-exe.txt", f"{NEW_ROOT}/bin/ah\n")
    if family == "pacman":
        for rel in [
            "agent-harbor-n.INSTALL",
            "agent-harbor-n-plus-one.INSTALL",
            "agent-harbor-n.pkg-files.txt",
            "agent-harbor-n-plus-one.pkg-files.txt",
        ]:
            write_text(root / rel, f"{rel}\n")
        if ai_tools:
            for rel in [
                "agent-harbor-ai-tools-n.INSTALL",
                "agent-harbor-ai-tools-n-plus-one.INSTALL",
                "agent-harbor-ai-tools-n.pkg-files.txt",
                "agent-harbor-ai-tools-n-plus-one.pkg-files.txt",
            ]:
                write_text(root / rel, f"{rel}\n")
    write_json(root / "assertions.json", base_assertions(family, ai_tools))


def write_family_proof(root: Path, family: str, ai_tools: bool = False) -> None:
    write_common_proof(root, family, ai_tools)
    if family == "deb":
        for label in [
            "apt-update",
            "apt-prereqs",
            f"apt-install-{VERSION_N}",
            "apt-upgrade-fault",
            "dpkg-configure-after-fault",
            "apt-repair-after-fault",
            "dpkg-query-after-failed-upgrade",
            "dpkg-query-after-repair",
        ]:
            log_pair(root, label)
        write_text(root / "apt-upgrade-fault.status", "1\n")
        write_text(root / "apt-upgrade-fault.expected-error-lines.log", "after successor daemon takeover\ndaemon rollback succeeded\n")
        write_text(root / "dpkg-audit-after-failed-upgrade.txt", "incomplete\n")
        write_text(root / "dpkg-audit-after-repair.txt", "")
    elif family == "rpm":
        for label in [
            "dnf-prereqs",
            f"dnf-install-{VERSION_N}",
            "dnf-upgrade-fault",
            "rpm-replacepkgs-after-fault",
            "rpm-query-after-failed-upgrade",
            "rpm-query-after-repair",
        ]:
            log_pair(root, label)
        write_text(root / "dnf-upgrade-fault.status", "1\n")
        rpm_error_lines = "rpm-ai-tools-upgrade-fault.expected-error-lines.log" if ai_tools else "rpm-upgrade-fault.expected-error-lines.log"
        write_text(root / rpm_error_lines, "after successor daemon takeover\ndaemon rollback succeeded\n")
        write_text(root / "rpm-fault-transaction-result.txt", "scriptlet failure\n")
        write_text(root / "rpm-recorded-n-plus-one-after-fault.txt", "true\n")
    elif family == "apk":
        write_text(root / "apk-bootstrap.log", "bootstrap\n")
        for label in [
            "apk-prereqs",
            f"apk-add-{VERSION_N}",
            "apk-upgrade-fault",
            "apk-fix-after-fault",
            "apk-index-repair-repo",
            "apk-query-after-failed-upgrade",
            "apk-query-after-repair",
        ]:
            log_pair(root, label)
        write_text(root / "apk-upgrade-fault.status", "1\n")
        write_text(root / "apk-upgrade-fault.expected-error-lines.log", "after successor daemon takeover\ndaemon rollback succeeded\n")
        write_text(root / "apk-repair-repository.txt", "/tmp/repo\n")
        write_text(root / "apk-recorded-n-plus-one-after-fault.txt", "true\n")
        write_text(root / "apk-scriptlet-env-probe.env", "PATH=/usr/bin\n")
        write_text(root / "apk-scriptlet-env-probe.fault", "AH_DAEMON_UPGRADE_FAULT=unset\nAH_DAEMON_ACTIVATION_FAULT=unset\n")
        write_text(root / "current-pointer-directory-fault.path", "/var/lib/agent-harbor/current\n")
        write_text(root / "current-pointer-directory-fault-cleared.path", "/var/lib/agent-harbor/current\n")
    elif family == "pacman":
        for label in [
            "pacman-prereqs",
            f"pacman-install-{VERSION_N}",
            "pacman-upgrade-fault",
            "pacman-reinstall-after-fault",
            "pacman-query-after-failed-upgrade",
            "pacman-query-after-repair",
            "pacman-files-after-failed-upgrade",
            "pacman-files-after-repair",
        ]:
            log_pair(root, label)
        write_text(root / "pacman-upgrade-fault.status", "0\n")
        pacman_error_lines = "pacman-ai-tools-upgrade-fault.expected-error-lines.log" if ai_tools else "pacman-upgrade-fault.expected-error-lines.log"
        write_text(root / pacman_error_lines, "after successor daemon takeover\ndaemon rollback succeeded\n")
        write_text(root / "pacman-fault-transaction-result.txt", "scriptlet failure\n")
        write_text(root / "pacman-recorded-n-plus-one-after-fault.txt", "true\n")
        write_text(root / "pacman-scriptlet-env-probe-install.env", "PATH=/usr/bin\n")
        write_text(root / "pacman-scriptlet-env-probe-upgrade.env", "AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication\n")
        write_text(root / "pacman-scriptlet-env-probe-upgrade.fault", "AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication\n")


def make_matrix_fixture(name: str, targets: list[str] | None = None) -> Path:
    matrix_dir = fixture_dir / name
    if matrix_dir.exists():
        shutil.rmtree(matrix_dir)
    matrix_dir.mkdir(parents=True)
    records = []
    selected = TARGETS if targets is None else targets
    for target in selected:
        family = FAMILY_BY_TARGET[target]
        proof_dir = matrix_dir / "proofs" / target
        write_family_proof(proof_dir, family, target in AI_TOOLS_TARGETS)
        log_path = matrix_dir / "subtests" / f"{target}.log"
        write_text(log_path, f"target={target}\nevidence: {proof_dir}\n")
        records.append({"target": target, "status": "passed", "exit_status": 0, "log_path": str(log_path), "evidence_dir": str(proof_dir)})
    write_json(matrix_dir / SUMMARY_NAME, {"run_id": name, "evidence_dir": str(matrix_dir), "results": records})
    return matrix_dir


def run_gate_case(name: str, matrix_dir: Path, expected_status: int) -> None:
    stdout_path = evidence_dir / f"{name}.stdout.log"
    stderr_path = evidence_dir / f"{name}.stderr.log"
    output = subprocess.run(
        [str(script_dir / "run-linux-native-package-post-takeover-rollback-evidence-gate.sh"), "--post-takeover-rollback-matrix-evidence-dir", str(matrix_dir)],
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=False,
    )
    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    text = output_text(output)
    parsed = parse_evidence(text)
    record: dict[str, Any] = {
        "case": name,
        "kind": "gate",
        "status": output.returncode,
        "stdout_log": str(stdout_path),
        "stderr_log": str(stderr_path),
        "evidence_dir": str(parsed) if parsed else None,
    }
    case_records.append(record)
    require(output.returncode == expected_status, f"{name}: gate returned {output.returncode}, expected {expected_status}")
    require(parsed is not None, f"{name}: gate output missing evidence line")
    if parsed is not None:
        summary = parsed / "post-takeover-rollback-evidence-gate-summary.json"
        record["summary"] = str(summary)
        require(summary.is_file(), f"{name}: missing gate summary {summary}")
        if summary.is_file():
            payload = read_json(summary)
            record["summary_status"] = payload.get("status")
            require(payload.get("status") == ("passed" if expected_status == 0 else "failed"), f"{name}: unexpected summary status {payload.get('status')!r}")
    require(SENTINEL not in text, f"{name}: output leaked fixture sentinel")


fixture_target_cmd = fixture_dir / "target-command.sh"
write_text(
    fixture_target_cmd,
    f"""#!/usr/bin/env bash
set -euo pipefail
target=${{1:?target required}}
root=${{AH_POST_TAKEOVER_MATRIX_FIXTURE_ROOT:?}}
case_name=${{AH_POST_TAKEOVER_MATRIX_FIXTURE_CASE:?}}
evidence="$root/$case_name/$target/evidence"
mkdir -p "$evidence"
printf '{{"target":"%s","status":"available"}}\\n' "$target" >"$evidence/assertions.json"
printf 'evidence: %s\\n' "$evidence"
if [ "${{AH_POST_TAKEOVER_MATRIX_FIXTURE_FAIL_TARGET:-}}" = "$target" ]; then
  printf '{SENTINEL} failure payload for %s\\n' "$target" >&2
  exit "${{AH_POST_TAKEOVER_MATRIX_FIXTURE_FAIL_STATUS:-47}}"
fi
""",
    executable=True,
)


def run_command_plan_case() -> None:
    wrapper = script_dir / "run-linux-native-package-post-takeover-rollback-matrix.sh"
    stdout_path = evidence_dir / "matrix-command-plan.stdout.log"
    stderr_path = evidence_dir / "matrix-command-plan.stderr.log"
    namespace = repo_root / "target" / "test-logs" / "native-linux-package-post-takeover-rollback-matrix"
    before = {path.name for path in namespace.iterdir()} if namespace.is_dir() else set()
    env = os.environ.copy()
    env["AH_NATIVE_PACKAGE_POST_TAKEOVER_ROLLBACK_MATRIX_TARGET_CMD"] = "/definitely/not/the/post-takeover-fixture"
    output = subprocess.run([str(wrapper), "--print-command-plan"], cwd=repo_root, env=env, text=True, capture_output=True, check=False)
    after = {path.name for path in namespace.iterdir()} if namespace.is_dir() else set()
    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    record: dict[str, Any] = {
        "case": "matrix-command-plan",
        "kind": "matrix-command-plan",
        "status": output.returncode,
        "stdout_log": str(stdout_path),
        "stderr_log": str(stderr_path),
    }
    case_records.append(record)
    require(output.returncode == 0, f"matrix command plan returned {output.returncode}")
    require(after == before, "matrix command plan created evidence directories")
    require("evidence:" not in output_text(output), "matrix command plan printed an evidence line")
    plan = json.loads(output.stdout)
    record["command_plan"] = plan
    require(plan.get("self_test_mode") is False, "matrix command plan unexpectedly enabled self-test mode")
    require(plan.get("target_command") == "just", "matrix command plan leaked self-test target command")
    require(plan.get("targets") == TARGETS, "matrix command plan target list mismatch")


def run_matrix_failure_case() -> None:
    wrapper = script_dir / "run-linux-native-package-post-takeover-rollback-matrix.sh"
    stdout_path = evidence_dir / "matrix-failing.stdout.log"
    stderr_path = evidence_dir / "matrix-failing.stderr.log"
    fail_target = TARGETS[1]
    env = os.environ.copy()
    env.update(
        {
            "AH_NATIVE_PACKAGE_POST_TAKEOVER_ROLLBACK_MATRIX_SELF_TEST": "1",
            "AH_NATIVE_PACKAGE_POST_TAKEOVER_ROLLBACK_MATRIX_TARGET_CMD": str(fixture_target_cmd),
            "AH_POST_TAKEOVER_MATRIX_FIXTURE_ROOT": str(evidence_dir / "nested-fixtures"),
            "AH_POST_TAKEOVER_MATRIX_FIXTURE_CASE": "matrix-failing",
            "AH_POST_TAKEOVER_MATRIX_FIXTURE_FAIL_TARGET": fail_target,
            "AH_POST_TAKEOVER_MATRIX_FIXTURE_FAIL_STATUS": "47",
        }
    )
    output = subprocess.run([str(wrapper)], cwd=repo_root, env=env, text=True, capture_output=True, check=False)
    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    text = output_text(output)
    parsed = parse_evidence(text)
    record: dict[str, Any] = {
        "case": "matrix-failing",
        "kind": "matrix",
        "status": output.returncode,
        "stdout_log": str(stdout_path),
        "stderr_log": str(stderr_path),
        "evidence_dir": str(parsed) if parsed else None,
    }
    case_records.append(record)
    require(output.returncode == 47, f"matrix failing case returned {output.returncode}")
    require(parsed is not None and parsed.is_dir(), "matrix failing case did not print an evidence dir")
    require(f"failed_target: {fail_target}" in text, "matrix failing case did not print failed_target")
    require("failed_evidence: " in text, "matrix failing case did not print failed_evidence")
    require(re.search(r"failed_log: .+ \([1-9][0-9]* bytes\)", text) is not None, "matrix failing case did not print failed_log with byte size")
    require(SENTINEL not in text, "matrix failure output dumped nested target stderr inline")
    if parsed is not None:
        summary = parsed / SUMMARY_NAME
        record["summary"] = str(summary)
        require(summary.is_file(), "matrix failing case did not write incremental summary")
        if summary.is_file():
            payload = read_json(summary)
            results = payload.get("results", [])
            require(any(item.get("target") == fail_target and item.get("status") == "failed" for item in results if isinstance(item, dict)), "matrix failing summary lacks failed target record")


good_matrix = make_matrix_fixture("good-matrix")
missing_matrix = make_matrix_fixture("missing-matrix", TARGETS[:-1])
wrong_matrix = make_matrix_fixture("wrong-matrix")
wrong_assertions = wrong_matrix / "proofs" / TARGETS[0] / "assertions.json"
wrong_payload = read_json(wrong_assertions)
wrong_payload["post_takeover_fault_restored_daemon_from_new_n_process"] = False
write_json(wrong_assertions, wrong_payload)
wrong_ai_matrix = make_matrix_fixture("wrong-ai-matrix")
wrong_ai_assertions = wrong_ai_matrix / "proofs" / TARGETS[4] / "assertions.json"
wrong_ai_payload = read_json(wrong_ai_assertions)
wrong_ai_payload["n_plus_one_activation_root_contains_ai_tools"] = False
write_json(wrong_ai_assertions, wrong_ai_payload)

run_gate_case("gate-good", good_matrix, 0)
run_gate_case("gate-missing-proof", missing_matrix, 1)
run_gate_case("gate-wrong-proof", wrong_matrix, 1)
run_gate_case("gate-wrong-ai-proof", wrong_ai_matrix, 1)
run_command_plan_case()
run_matrix_failure_case()

payload = {
    "status": "failed" if failures else "passed",
    "evidence_dir": str(evidence_dir),
    "cases": case_records,
    "checks": {
        "gate_accepts_complete_fixture": any(case["case"] == "gate-good" and case["status"] == 0 for case in case_records),
        "gate_fails_missing_fixture": any(case["case"] == "gate-missing-proof" and case["status"] != 0 for case in case_records),
        "gate_fails_wrong_fixture": any(case["case"] == "gate-wrong-proof" and case["status"] != 0 for case in case_records),
        "gate_fails_wrong_ai_tools_fixture": any(case["case"] == "gate-wrong-ai-proof" and case["status"] != 0 for case in case_records),
        "matrix_command_override_ignored_without_self_test": any(case["case"] == "matrix-command-plan" and case["status"] == 0 for case in case_records),
        "matrix_failure_exports_compact_failed_evidence": any(case["case"] == "matrix-failing" and case["status"] == 47 for case in case_records),
    },
    "failures": failures,
}
write_json(assertions_path, payload)
if failures:
    print("post-takeover rollback evidence gate self-test failed", file=sys.stderr)
    for failure in failures[:30]:
        print(f"failure: {failure}", file=sys.stderr)
    if len(failures) > 30:
        print(f"failure: ... {len(failures) - 30} more", file=sys.stderr)
    raise SystemExit(1)
PY

  trap - EXIT
  printf 'native_linux_package_post_takeover_rollback_evidence_gate_self_test passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
