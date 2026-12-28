#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-rollback-evidence-gate/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
PREPARED_MATRIX_LOG="$EVIDENCE_DIR/prepared-rollback-matrix.log"
SUMMARY_JSON="$EVIDENCE_DIR/rollback-evidence-gate-summary.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

INPUT_DIR=${AH_NATIVE_LINUX_PACKAGE_ROLLBACK_EVIDENCE_INPUT_DIR:-}
INPUT_KIND=auto
FAILED_LOG=""

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'linux_native_package_rollback_evidence_gate failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  if [ -n "$FAILED_LOG" ] && [ -f "$FAILED_LOG" ]; then
    printf 'failed_log: %s (%s bytes)\n' "$FAILED_LOG" "$(wc -c <"$FAILED_LOG")" >&2
  fi
  find "$EVIDENCE_DIR" -maxdepth 2 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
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

usage() {
  cat <<'EOF'
usage: run-linux-native-package-rollback-evidence-gate.sh [--prepared-rollback-matrix-evidence-dir DIR | --rollback-matrix-evidence-dir DIR]

Without an input directory, runs the prepared Linux native package rollback
matrix and validates the fresh nested proof evidence.
AH_NATIVE_LINUX_PACKAGE_ROLLBACK_EVIDENCE_INPUT_DIR may point at an existing
prepared rollback matrix or raw rollback matrix evidence directory for local
triage.
EOF
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --prepared-rollback-matrix-evidence-dir)
      [ "$#" -ge 2 ] || {
        usage >&2
        exit 2
      }
      INPUT_DIR=$2
      INPUT_KIND=prepared
      shift 2
      ;;
    --rollback-matrix-evidence-dir)
      [ "$#" -ge 2 ] || {
        usage >&2
        exit 2
      }
      INPUT_DIR=$2
      INPUT_KIND=matrix
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      if [ -z "$INPUT_DIR" ]; then
        INPUT_DIR=$1
        INPUT_KIND=auto
        shift
      else
        usage >&2
        exit 2
      fi
      ;;
    esac
  done
}

parse_line_value() {
  local prefix=$1
  local log_file=$2
  awk -v prefix="$prefix" 'index($0, prefix) == 1 { value = substr($0, length(prefix) + 1) } END { if (value != "") print value }' "$log_file"
}

run_prepared_rollback_matrix() {
  log "running prepared Linux native package rollback matrix"
  FAILED_LOG="$PREPARED_MATRIX_LOG"
  "$SCRIPT_DIR/run-linux-native-package-prepared-rollback-matrix.sh" >"$PREPARED_MATRIX_LOG" 2>&1

  INPUT_DIR=$(parse_line_value "evidence: " "$PREPARED_MATRIX_LOG")
  INPUT_KIND=prepared
  if [ -z "$INPUT_DIR" ]; then
    printf 'prepared rollback matrix did not print an evidence line\n' >>"$PREPARED_MATRIX_LOG"
    exit 1
  fi
  log "prepared rollback matrix evidence dir: $INPUT_DIR"
}

validate_evidence() {
  log "validating nested rollback proof evidence from $INPUT_DIR"
  FAILED_LOG="$HOST_LOG"
  python3 - "$SUMMARY_JSON" "$run_id" "$EVIDENCE_DIR" "$INPUT_DIR" "$INPUT_KIND" <<'PY'
import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

summary_path = Path(sys.argv[1])
run_id = sys.argv[2]
gate_evidence_dir = Path(sys.argv[3])
input_dir = Path(sys.argv[4]).resolve()
input_kind = sys.argv[5]

ACTIVATION_STORE = "/var/lib/agent-harbor"
EXPECTED_TARGETS = [
    "test-native-linux-deb-rollback-upgrade",
    "test-native-linux-rpm-rollback-upgrade",
    "test-native-linux-apk-rollback-upgrade",
    "test-native-linux-pacman-rollback-upgrade",
    "test-native-linux-deb-ai-tools-rollback-upgrade",
    "test-native-linux-rpm-ai-tools-rollback-upgrade",
    "test-native-linux-apk-ai-tools-rollback-upgrade",
    "test-native-linux-pacman-ai-tools-rollback-upgrade",
]


@dataclass(frozen=True)
class ProofSpec:
    target: str
    family: str
    fault_tool: str
    package_manager_fault_assertion: str
    repair_assertion: str
    repair_success_assertion: str
    old_survival_assertion: str
    old_set_survival_assertion: str
    fault_status_key: str
    ai_tools: bool = False
    fault_route: str = "before-adoption"
    repair_current_assertion: str = "current_metadata_advanced_to_n_plus_one_after_repair"


SPECS = {
    "test-native-linux-deb-rollback-upgrade": ProofSpec(
        target="test-native-linux-deb-rollback-upgrade",
        family="deb",
        fault_tool="apt",
        package_manager_fault_assertion="deb_rollback_upgrade_used_apt_for_faulted_attempt",
        repair_assertion="deb_rollback_upgrade_used_dpkg_configure_for_repair",
        repair_success_assertion="dpkg_configure_retry_succeeded",
        old_survival_assertion="old_runner_survived_faulted_apt_upgrade",
        old_set_survival_assertion="old_n_runners_survived_retry",
        fault_status_key="faulted_apt_status",
        repair_current_assertion="current_metadata_advanced_to_n_plus_one_after_retry",
    ),
    "test-native-linux-rpm-rollback-upgrade": ProofSpec(
        target="test-native-linux-rpm-rollback-upgrade",
        family="rpm",
        fault_tool="dnf",
        package_manager_fault_assertion="rpm_rollback_upgrade_used_dnf_for_faulted_attempt",
        repair_assertion="rpm_rollback_upgrade_used_rpm_replacepkgs_for_repair",
        repair_success_assertion="rpm_replacepkgs_repair_succeeded",
        old_survival_assertion="old_runner_survived_faulted_dnf_upgrade",
        old_set_survival_assertion="old_n_runners_survived_repair",
        fault_status_key="faulted_dnf_status",
    ),
    "test-native-linux-apk-rollback-upgrade": ProofSpec(
        target="test-native-linux-apk-rollback-upgrade",
        family="apk",
        fault_tool="apk",
        package_manager_fault_assertion="apk_rollback_upgrade_used_apk_add_for_faulted_attempt",
        repair_assertion="apk_rollback_upgrade_used_apk_fix_reinstall_for_repair",
        repair_success_assertion="apk_fix_reinstall_repair_succeeded",
        old_survival_assertion="old_runner_survived_faulted_apk_upgrade",
        old_set_survival_assertion="old_n_runners_survived_repair",
        fault_status_key="faulted_apk_status",
        fault_route="unsupported-runner-protocol",
    ),
    "test-native-linux-pacman-rollback-upgrade": ProofSpec(
        target="test-native-linux-pacman-rollback-upgrade",
        family="pacman",
        fault_tool="pacman",
        package_manager_fault_assertion="pacman_rollback_upgrade_used_pacman_u_for_faulted_attempt",
        repair_assertion="pacman_rollback_upgrade_used_pacman_u_reinstall_for_repair",
        repair_success_assertion="pacman_reinstall_repair_succeeded",
        old_survival_assertion="old_runner_survived_faulted_pacman_upgrade",
        old_set_survival_assertion="old_n_runners_survived_repair",
        fault_status_key="faulted_pacman_status",
    ),
    "test-native-linux-deb-ai-tools-rollback-upgrade": ProofSpec(
        target="test-native-linux-deb-ai-tools-rollback-upgrade",
        family="deb",
        fault_tool="apt",
        package_manager_fault_assertion="deb_ai_tools_rollback_upgrade_used_apt_for_faulted_attempt",
        repair_assertion="deb_ai_tools_rollback_upgrade_used_dpkg_configure_for_repair",
        repair_success_assertion="dpkg_configure_retry_succeeded",
        old_survival_assertion="old_ai_tool_runner_survived_faulted_apt_upgrade",
        old_set_survival_assertion="old_n_ai_tool_runners_survived_retry",
        fault_status_key="faulted_apt_status",
        ai_tools=True,
        repair_current_assertion="current_metadata_advanced_to_n_plus_one_after_retry",
    ),
    "test-native-linux-rpm-ai-tools-rollback-upgrade": ProofSpec(
        target="test-native-linux-rpm-ai-tools-rollback-upgrade",
        family="rpm",
        fault_tool="dnf",
        package_manager_fault_assertion="rpm_ai_tools_rollback_upgrade_used_dnf_for_faulted_attempt",
        repair_assertion="rpm_ai_tools_rollback_upgrade_used_rpm_replacepkgs_for_repair",
        repair_success_assertion="rpm_replacepkgs_repair_succeeded",
        old_survival_assertion="old_ai_tool_runner_survived_faulted_dnf_upgrade",
        old_set_survival_assertion="old_n_ai_tool_runners_survived_repair",
        fault_status_key="faulted_dnf_status",
        ai_tools=True,
    ),
    "test-native-linux-apk-ai-tools-rollback-upgrade": ProofSpec(
        target="test-native-linux-apk-ai-tools-rollback-upgrade",
        family="apk",
        fault_tool="apk",
        package_manager_fault_assertion="apk_ai_tools_rollback_upgrade_used_apk_add_for_faulted_attempt",
        repair_assertion="apk_ai_tools_rollback_upgrade_used_apk_fix_reinstall_for_repair",
        repair_success_assertion="apk_fix_reinstall_repair_succeeded",
        old_survival_assertion="old_ai_tool_runner_survived_faulted_apk_upgrade",
        old_set_survival_assertion="old_n_ai_tool_runners_survived_repair",
        fault_status_key="faulted_apk_status",
        ai_tools=True,
        fault_route="unsupported-runner-protocol",
    ),
    "test-native-linux-pacman-ai-tools-rollback-upgrade": ProofSpec(
        target="test-native-linux-pacman-ai-tools-rollback-upgrade",
        family="pacman",
        fault_tool="pacman",
        package_manager_fault_assertion="pacman_ai_tools_rollback_upgrade_used_pacman_u_for_faulted_attempt",
        repair_assertion="pacman_ai_tools_rollback_upgrade_used_pacman_u_reinstall_for_repair",
        repair_success_assertion="pacman_reinstall_repair_succeeded",
        old_survival_assertion="old_ai_tool_runner_survived_faulted_pacman_upgrade",
        old_set_survival_assertion="old_n_ai_tool_runners_survived_repair",
        fault_status_key="faulted_pacman_status",
        ai_tools=True,
    ),
}


class ProofValidator:
    def __init__(self, spec: ProofSpec, evidence_dir: Path) -> None:
        self.spec = spec
        self.evidence_dir = evidence_dir
        self.artifacts: list[dict[str, Any]] = []
        self.assertion_checks: list[dict[str, Any]] = []
        self.failures: list[str] = []
        self.assertions: dict[str, Any] = {}
        self.version_n = ""
        self.version_n_plus_one = ""

    def rel(self, path: Path) -> str:
        try:
            return str(path.relative_to(self.evidence_dir))
        except ValueError:
            return str(path)

    def require_file(self, relative: str, *, nonempty: bool = False) -> Path:
        path = self.evidence_dir / relative
        present = path.is_file()
        size = path.stat().st_size if present else None
        ok = present and (not nonempty or bool(size))
        self.artifacts.append(
            {
                "path": relative,
                "kind": "file",
                "required": True,
                "present": present,
                "bytes": size,
                "nonempty_required": nonempty,
                "status": "passed" if ok else "failed",
            }
        )
        if not ok:
            if present:
                self.failures.append(f"{relative} is empty")
            else:
                self.failures.append(f"missing file {relative}")
        return path

    def require_any_file(self, label: str, relatives: list[str], *, nonempty: bool = False) -> Path | None:
        matches = [
            self.evidence_dir / relative
            for relative in relatives
            if (self.evidence_dir / relative).is_file()
            and (not nonempty or (self.evidence_dir / relative).stat().st_size > 0)
        ]
        self.artifacts.append(
            {
                "path": label,
                "kind": "any-file",
                "required": True,
                "candidates": relatives,
                "matches": [self.rel(match) for match in matches],
                "status": "passed" if matches else "failed",
            }
        )
        if not matches:
            self.failures.append(f"missing one of {label}: {', '.join(relatives)}")
            return None
        return matches[0]

    def require_log_pair(self, label: str) -> None:
        self.require_file(f"{label}.stdout.log")
        self.require_file(f"{label}.stderr.log")

    def require_dir_with_json(self, relative: str) -> list[Path]:
        path = self.evidence_dir / relative
        files = sorted(path.glob("*.json")) if path.is_dir() else []
        ok = bool(files)
        self.artifacts.append(
            {
                "path": relative,
                "kind": "directory",
                "required": True,
                "present": path.is_dir(),
                "json_files": [self.rel(file) for file in files],
                "status": "passed" if ok else "failed",
            }
        )
        if not ok:
            self.failures.append(f"missing non-empty JSON snapshot directory {relative}")
        return files

    def check(self, name: str, ok: bool, detail: Any = None) -> None:
        self.assertion_checks.append(
            {
                "name": name,
                "status": "passed" if ok else "failed",
                "detail": detail,
            }
        )
        if not ok:
            self.failures.append(f"assertion check failed: {name}: {detail}")

    def load_json(self, relative: str) -> dict[str, Any]:
        path = self.require_file(relative, nonempty=True)
        if not path.is_file():
            return {}
        try:
            with path.open("r", encoding="utf-8") as handle:
                payload = json.load(handle)
        except Exception as exc:
            self.failures.append(f"{relative} is not valid JSON: {exc}")
            return {}
        self.check(f"{relative} parses as JSON", isinstance(payload, dict))
        return payload if isinstance(payload, dict) else {}

    def require_text_contains(self, relative: str, needle: str) -> None:
        path = self.require_file(relative, nonempty=True)
        if not path.is_file():
            return
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except Exception as exc:
            self.failures.append(f"could not read {relative}: {exc}")
            return
        self.check(f"{relative} contains {needle}", needle in text)

    def require_any_text_contains(self, label: str, relatives: list[str], needle: str) -> None:
        path = self.require_any_file(label, relatives, nonempty=True)
        if path is None:
            return
        text = path.read_text(encoding="utf-8", errors="replace")
        self.check(f"{self.rel(path)} contains {needle}", needle in text)

    def assert_true(self, key: str) -> None:
        self.check(f"{key} is true", self.assertions.get(key) is True, self.assertions.get(key))

    def validate(self) -> dict[str, Any]:
        if not self.evidence_dir.is_dir():
            self.failures.append(f"evidence directory does not exist: {self.evidence_dir}")
            return self.result()

        self.require_file("host.log", nonempty=True)
        self.require_file("docker.log", nonempty=True)
        self.require_file("versions.txt", nonempty=True)
        self.require_file("packages.txt", nonempty=True)
        self.require_file("build-portable-binaries.log", nonempty=True)
        self.require_file("cleanup-refusal.status", nonempty=True)
        self.require_log_pair("cleanup-refusal")
        self.require_log_pair("cleanup-success")
        self.require_log_pair("ah-version-n")

        self.assertions = self.load_json("assertions.json")
        self.version_n = str(self.assertions.get("version_n") or "")
        self.version_n_plus_one = str(self.assertions.get("version_n_plus_one") or "")
        old_root = f"{ACTIVATION_STORE}/versions/{self.version_n}"
        new_root = f"{ACTIVATION_STORE}/versions/{self.version_n_plus_one}"

        self.check("version_n is present", bool(self.version_n), self.version_n)
        self.check("version_n_plus_one is present", bool(self.version_n_plus_one), self.version_n_plus_one)
        self.check(
            "version_n and version_n_plus_one differ",
            bool(self.version_n and self.version_n_plus_one and self.version_n != self.version_n_plus_one),
            {"version_n": self.version_n, "version_n_plus_one": self.version_n_plus_one},
        )

        self.validate_package_build_artifacts()
        self.validate_package_manager_artifacts()
        self.validate_activation_rollback_artifacts(old_root, new_root)
        if self.spec.ai_tools:
            self.validate_ai_tools_artifacts(old_root, new_root)
        else:
            self.validate_core_runner_artifacts(old_root, new_root)
        return self.result()

    def result(self) -> dict[str, Any]:
        status = "passed" if not self.failures else "failed"
        return {
            "target": self.spec.target,
            "family": self.spec.family,
            "proof_kind": "ai-tools" if self.spec.ai_tools else "core",
            "evidence_dir": str(self.evidence_dir),
            "status": status,
            "failures": self.failures,
            "required_artifacts": self.artifacts,
            "assertion_checks": self.assertion_checks,
        }

    def validate_package_build_artifacts(self) -> None:
        # agent-harbor depends on both components at its own version, so
        # every harness builds the three (BPP-M2p, PKG-AREQ10).
        packages = ["agent-harbor-fs", "agent-harbor-ai-tools", "agent-harbor"]
        for package in packages:
            for version in [self.version_n, self.version_n_plus_one]:
                if version:
                    self.require_file(f"build-{package}-{version}.log", nonempty=True)
                    self.require_file(f"{package}-{version}.nfpm.yaml", nonempty=True)

        if self.spec.family == "pacman":
            self.require_file("agent-harbor-n.INSTALL", nonempty=True)
            self.require_file("agent-harbor-n-plus-one.INSTALL", nonempty=True)
            self.require_file("agent-harbor-n.pkg-files.txt", nonempty=True)
            self.require_file("agent-harbor-n-plus-one.pkg-files.txt", nonempty=True)
            if self.spec.ai_tools:
                self.require_file("agent-harbor-ai-tools-n.INSTALL", nonempty=True)
                self.require_file("agent-harbor-ai-tools-n-plus-one.INSTALL", nonempty=True)
                self.require_file("agent-harbor-ai-tools-n.pkg-files.txt", nonempty=True)
                self.require_file("agent-harbor-ai-tools-n-plus-one.pkg-files.txt", nonempty=True)

    def validate_package_manager_artifacts(self) -> None:
        if self.spec.family == "deb":
            self.require_log_pair("apt-update")
            self.require_log_pair("apt-prereqs")
            if self.version_n:
                self.require_log_pair(f"apt-install-{self.version_n}")
            self.require_log_pair("apt-upgrade-fault")
            self.require_file("apt-upgrade-fault.status", nonempty=True)
            self.require_file("apt-upgrade-fault.expected-error-lines.log", nonempty=True)
            self.require_log_pair("apt-repair-after-fault")
            self.require_log_pair("dpkg-configure-after-fault")
            self.require_file("dpkg-audit-after-failed-upgrade.txt")
            self.require_file("dpkg-audit-after-repair.txt")
            self.require_log_pair("dpkg-query-after-failed-upgrade")
            self.require_log_pair("dpkg-query-after-repair")
        elif self.spec.family == "rpm":
            self.require_log_pair("dnf-prereqs")
            if self.version_n:
                self.require_log_pair(f"dnf-install-{self.version_n}")
            self.require_log_pair("dnf-upgrade-fault")
            self.require_file("dnf-upgrade-fault.status", nonempty=True)
            self.require_any_file(
                "RPM fault expected-error lines",
                [
                    "rpm-upgrade-fault.expected-error-lines.log",
                    "rpm-ai-tools-upgrade-fault.expected-error-lines.log",
                ],
                nonempty=True,
            )
            self.require_log_pair("rpm-replacepkgs-after-fault")
            self.require_file("rpm-fault-transaction-result.txt", nonempty=True)
            self.require_file("rpm-recorded-n-plus-one-after-fault.txt", nonempty=True)
            self.require_log_pair("rpm-query-after-failed-upgrade")
            self.require_log_pair("rpm-query-after-repair")
        elif self.spec.family == "apk":
            self.require_file("apk-bootstrap.log", nonempty=True)
            self.require_log_pair("apk-prereqs")
            if self.version_n:
                self.require_log_pair(f"apk-add-{self.version_n}")
            self.require_log_pair("apk-upgrade-fault")
            self.require_file("apk-upgrade-fault.status", nonempty=True)
            self.require_file("apk-upgrade-fault.expected-error-lines.log", nonempty=True)
            self.require_log_pair("apk-fix-after-fault")
            self.require_log_pair("apk-index-repair-repo")
            self.require_file("apk-recorded-n-plus-one-after-fault.txt", nonempty=True)
            self.require_file("apk-scriptlet-env-probe.env", nonempty=True)
            self.require_file("apk-scriptlet-env-probe.fault", nonempty=True)
            self.require_file("stale-runner-live-reference-before-fault.json", nonempty=True)
            self.require_file("stale-runner-live-reference-removed.path", nonempty=True)
            self.require_file("unsupported-runner-live-reference-before-fault.json", nonempty=True)
            self.require_file("unsupported-runner-refusal.log", nonempty=True)
            self.require_text_contains("unsupported-runner-refusal.log", "declares unsupported protocol version")
            self.require_log_pair("apk-query-after-failed-upgrade")
            self.require_log_pair("apk-query-after-repair")
        elif self.spec.family == "pacman":
            self.require_log_pair("pacman-prereqs")
            if self.version_n:
                self.require_log_pair(f"pacman-install-{self.version_n}")
            self.require_log_pair("pacman-upgrade-fault")
            self.require_file("pacman-upgrade-fault.status", nonempty=True)
            self.require_any_file(
                "Pacman fault expected-error lines",
                [
                    "pacman-upgrade-fault.expected-error-lines.log",
                    "pacman-ai-tools-upgrade-fault.expected-error-lines.log",
                ],
                nonempty=False,
            )
            self.require_log_pair("pacman-reinstall-after-fault")
            self.require_file("pacman-fault-transaction-result.txt", nonempty=True)
            self.require_file("pacman-recorded-n-plus-one-after-fault.txt", nonempty=True)
            self.require_file("pacman-scriptlet-env-probe-install.env", nonempty=True)
            self.require_file("pacman-scriptlet-env-probe-upgrade.env", nonempty=True)
            self.require_file("pacman-scriptlet-env-probe-upgrade.fault", nonempty=True)
            self.require_log_pair("pacman-query-after-failed-upgrade")
            self.require_log_pair("pacman-query-after-repair")
            self.require_log_pair("pacman-files-after-failed-upgrade")
            self.require_log_pair("pacman-files-after-repair")

        self.assert_true(self.spec.package_manager_fault_assertion)
        self.assert_true(self.spec.repair_assertion)
        self.assert_true(self.spec.repair_success_assertion)

        fault_status = self.assertions.get(self.spec.fault_status_key)
        self.check(
            f"{self.spec.fault_status_key} is recorded",
            isinstance(fault_status, int),
            fault_status,
        )
        if self.spec.family in {"deb", "apk"}:
            self.check(f"{self.spec.fault_status_key} is nonzero", isinstance(fault_status, int) and fault_status != 0, fault_status)
        if self.spec.family == "pacman":
            self.check("faulted_pacman_status records observed Pacman status 0", fault_status == 0, fault_status)

        if self.spec.family == "apk":
            self.check("APK fault route uses a live runner of an unsupported protocol", self.assertions.get("fault_injection_route") == self.spec.fault_route, self.assertions.get("fault_injection_route"))
            self.assert_true("stale_runner_live_reference_created")
            self.assert_true("stale_runner_live_reference_kept_by_refused_upgrade")
            self.assert_true("stale_runner_live_reference_removed_by_repair")
            self.assert_true("unsupported_runner_live_reference_created")
            self.assert_true("unsupported_runner_refusal_reported")
            self.assert_true("unsupported_runner_ended_before_repair")
        else:
            self.check("fault is before-adoption", self.assertions.get("fault") == self.spec.fault_route, self.assertions.get("fault"))

        if self.spec.family in {"rpm", "apk", "pacman"}:
            self.assert_true(f"{self.spec.family}_recorded_n_plus_one_after_fault")
            self.assert_true("scriptlet_failure_evidence_recorded")
        if self.spec.family in {"apk", "pacman"}:
            self.assert_true(f"{self.spec.family}_scriptlet_environment_probe_recorded")
        if self.spec.family == "apk":
            self.check(
                "apk_scriptlet_preserved_ah_daemon_upgrade_fault records stripped package-manager environment",
                self.assertions.get("apk_scriptlet_preserved_ah_daemon_upgrade_fault") is False,
                self.assertions.get("apk_scriptlet_preserved_ah_daemon_upgrade_fault"),
            )
        if self.spec.family == "pacman":
            self.assert_true("pacman_scriptlet_preserved_ah_daemon_upgrade_fault")

    def validate_activation_rollback_artifacts(self, old_root: str, new_root: str) -> None:
        current_after_install = self.load_json("current-after-install-n.json")
        current_after_fault = self.load_json("current-after-failed-upgrade.json")
        current_after_repair = self.load_json("current-after-repair.json")
        current_final_pass = self.load_json("current-final-pass.json")

        self.check("current after install points at version N", current_after_install.get("root") == old_root, current_after_install)
        self.check("current after fault remains version N", current_after_fault.get("root") == old_root, current_after_fault)
        self.check("current after repair points at version N+1", current_after_repair.get("root") == new_root, current_after_repair)
        self.check("current final pass points at version N+1", current_final_pass.get("root") == new_root, current_final_pass)

        self.require_file("activation-store-after-install-n.tree", nonempty=True)
        self.require_file("activation-store-after-failed-upgrade.tree", nonempty=True)
        self.require_file("activation-store-after-repair.tree", nonempty=True)
        self.require_file("activation-store-final-pass.tree", nonempty=True)
        self.require_text_contains("activation-store-after-failed-upgrade.tree", old_root)
        self.require_text_contains("activation-store-after-repair.tree", new_root)
        self.require_dir_with_json("live-references-after-failed-upgrade")
        self.require_dir_with_json("live-references-after-repair")
        self.require_dir_with_json("live-references-final-pass")

        self.require_any_text_contains(
            "daemon before-fault executable evidence",
            [
                "daemon-before-upgrade.proc-exe.txt",
                "daemon-before-failed-upgrade.proc-exe.txt",
            ],
            old_root,
        )
        self.require_text_contains("daemon-after-failed-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("daemon-after-repair.proc-exe.txt", new_root)
        self.require_file("daemon-after-failed-upgrade.pid.json", nonempty=True)
        self.require_file("daemon-after-repair.pid.json", nonempty=True)
        self.require_file("daemon-final-pass.pid.json", nonempty=True)

        before = self.assertions.get("daemon_pid_before")
        after_fault = self.assertions.get("daemon_pid_after_fault")
        after = self.assertions.get("daemon_pid_after")
        self.check("daemon_pid_before is a positive integer", isinstance(before, int) and before > 0, before)
        self.check("daemon_pid_after_fault is a positive integer", isinstance(after_fault, int) and after_fault > 0, after_fault)
        self.check("daemon_pid_after is a positive integer", isinstance(after, int) and after > 0, after)
        self.check("daemon stayed unchanged after fault", isinstance(before, int) and before == after_fault, {"before": before, "after_fault": after_fault})
        self.check("daemon advanced after repair", isinstance(before, int) and isinstance(after, int) and before != after, {"before": before, "after": after})

        self.assert_true("current_metadata_stayed_on_n_after_fault")
        self.assert_true(self.spec.repair_current_assertion)
        self.assert_true("daemon_pid_unchanged_after_fault")
        self.assert_true(f"daemon_handoff_observed_after_{'retry' if self.spec.family == 'deb' else 'repair'}")
        self.assert_true("cleanup_removed_old_after_runners_exit")
        if self.spec.ai_tools:
            self.assert_true("cleanup_refused_live_old_ai_tool_runners")
        else:
            self.assert_true("cleanup_refused_live_old_runners")

    def validate_core_runner_artifacts(self, old_root: str, new_root: str) -> None:
        self.require_file("old.ahr", nonempty=True)
        self.require_file("post-failure.ahr", nonempty=True)
        self.require_file("new.ahr", nonempty=True)
        self.require_log_pair("old-runner")
        self.require_log_pair("post-failure-runner")
        self.require_log_pair("new-runner")
        old_manifest = self.load_json("old-runner.manifest.json")
        post_failure_manifest = self.load_json("post-failure-runner.manifest.json")
        new_manifest = self.load_json("new-runner.manifest.json")

        self.require_text_contains("old-runner-before-failed-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("old-runner-after-failed-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("old-runner-after-repair.proc-exe.txt", old_root)
        self.require_text_contains("post-failure-runner-before-repair.proc-exe.txt", old_root)
        self.require_text_contains("post-failure-runner-after-repair.proc-exe.txt", old_root)
        self.require_text_contains("new-runner-after-repair.proc-exe.txt", new_root)

        self.check("old runner manifest payload root is version N", old_manifest.get("payload_root") == old_root, old_manifest)
        self.check("post-failure runner manifest payload root is version N", post_failure_manifest.get("payload_root") == old_root, post_failure_manifest)
        self.check("new runner manifest payload root is version N+1", new_manifest.get("payload_root") == new_root, new_manifest)
        self.assert_true(self.spec.old_survival_assertion)
        self.assert_true(self.spec.old_set_survival_assertion)
        self.check("post_failure_runner_payload_root assertion is version N", self.assertions.get("post_failure_runner_payload_root") == old_root, self.assertions.get("post_failure_runner_payload_root"))
        self.check("new_runner_payload_root assertion is version N+1", self.assertions.get("new_runner_payload_root") == new_root, self.assertions.get("new_runner_payload_root"))

    def validate_ai_tools_artifacts(self, old_root: str, new_root: str) -> None:
        self.require_file("old-ai-tool-runner.ahr", nonempty=True)
        self.require_file("post-failure-ai-tool-runner.ahr", nonempty=True)
        self.require_file("new-ai-tool-runner.ahr", nonempty=True)
        self.require_log_pair("old-ai-tool-runner")
        self.require_log_pair("post-failure-ai-tool-runner")
        self.require_log_pair("new-ai-tool-runner")
        old_manifest = self.load_json("old-ai-tool-runner.manifest.json")
        post_failure_manifest = self.load_json("post-failure-ai-tool-runner.manifest.json")
        new_manifest = self.load_json("new-ai-tool-runner.manifest.json")

        self.require_text_contains("old-ai-tool-runner-before-failed-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("old-ai-tool-runner-after-failed-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("old-ai-tool-runner-after-repair.proc-exe.txt", old_root)
        self.require_text_contains("post-failure-ai-tool-runner-before-repair.proc-exe.txt", old_root)
        self.require_text_contains("post-failure-ai-tool-runner-after-repair.proc-exe.txt", old_root)
        self.require_text_contains("new-ai-tool-runner-after-repair.proc-exe.txt", new_root)

        self.require_text_contains("old-codex.ready", f"version={self.version_n}")
        self.require_text_contains("old-codex.ready", f"runtime_root={old_root}")
        self.require_text_contains("post-failure-codex.ready", f"version={self.version_n}")
        self.require_text_contains("post-failure-codex.ready", f"runtime_root={old_root}")
        self.require_text_contains("new-codex.ready", f"version={self.version_n_plus_one}")
        self.require_text_contains("new-codex.ready", f"runtime_root={new_root}")
        self.require_text_contains("old-codex-before-failed-upgrade.cmdline.txt", f"{old_root}/bin/codex")
        self.require_text_contains("old-codex-after-failed-upgrade.cmdline.txt", f"{old_root}/bin/codex")
        self.require_text_contains("old-codex-after-repair.cmdline.txt", f"{old_root}/bin/codex")
        self.require_text_contains("post-failure-codex-before-repair.cmdline.txt", f"{old_root}/bin/codex")
        self.require_text_contains("post-failure-codex-after-repair.cmdline.txt", f"{old_root}/bin/codex")
        self.require_text_contains("new-codex-after-repair.cmdline.txt", f"{new_root}/bin/codex")
        self.require_log_pair("codex-direct-n")
        self.require_log_pair("codex-direct-after-failed-upgrade")
        self.require_log_pair("codex-direct-after-repair")
        self.require_text_contains("codex-direct-n.stdout.log", f"runtime_root={old_root}")
        self.require_text_contains("codex-direct-after-failed-upgrade.stdout.log", f"runtime_root={old_root}")
        self.require_text_contains("codex-direct-after-repair.stdout.log", f"runtime_root={new_root}")

        self.check("old AI-tool runner manifest payload root is version N", old_manifest.get("payload_root") == old_root, old_manifest)
        self.check("post-failure AI-tool runner manifest payload root is version N", post_failure_manifest.get("payload_root") == old_root, post_failure_manifest)
        self.check("new AI-tool runner manifest payload root is version N+1", new_manifest.get("payload_root") == new_root, new_manifest)
        self.assert_true(self.spec.old_survival_assertion)
        self.assert_true(f"old_codex_survived_faulted_{self.spec.fault_tool}_upgrade")
        self.assert_true(self.spec.old_set_survival_assertion)
        self.assert_true("n_plus_one_activation_root_contains_ai_tools")
        self.assert_true("ai_tool_payloads_are_deterministic_shell_fixtures")
        self.check("post_failure_runner_payload_root assertion is version N", self.assertions.get("post_failure_runner_payload_root") == old_root, self.assertions.get("post_failure_runner_payload_root"))
        self.check("new_runner_payload_root assertion is version N+1", self.assertions.get("new_runner_payload_root") == new_root, self.assertions.get("new_runner_payload_root"))
        self.check("post_failure_direct_codex_payload_root assertion is version N", self.assertions.get("post_failure_direct_codex_payload_root") == old_root, self.assertions.get("post_failure_direct_codex_payload_root"))
        self.check("new_direct_codex_payload_root assertion is version N+1", self.assertions.get("new_direct_codex_payload_root") == new_root, self.assertions.get("new_direct_codex_payload_root"))


def load_json_file(path: Path) -> dict[str, Any]:
    with path.open("r", encoding="utf-8") as handle:
        payload = json.load(handle)
    if not isinstance(payload, dict):
        raise ValueError(f"{path} did not contain a JSON object")
    return payload


def resolve_matrix_evidence_dir() -> tuple[str, Path, dict[str, Any] | None]:
    if not input_dir.is_dir():
        raise ValueError(f"input evidence directory does not exist: {input_dir}")

    prepared_summary = input_dir / "prepared-rollback-matrix-summary.json"
    matrix_summary = input_dir / "rollback-matrix-summary.json"

    if input_kind == "prepared" or (input_kind == "auto" and prepared_summary.is_file()):
        summary = load_json_file(prepared_summary)
        matrix_dir = Path(str(summary.get("matrix_evidence_dir") or "")).resolve()
        if not matrix_dir.is_dir():
            raise ValueError(f"prepared rollback matrix summary points at missing matrix_evidence_dir: {matrix_dir}")
        return "prepared", matrix_dir, summary

    if input_kind == "matrix" or (input_kind == "auto" and matrix_summary.is_file()):
        return "matrix", input_dir, None

    raise ValueError(
        f"input evidence directory is neither a prepared rollback matrix nor raw rollback matrix evidence dir: {input_dir}"
    )


def validate_matrix_summary(matrix_dir: Path) -> tuple[dict[str, Any], list[str]]:
    matrix_summary_path = matrix_dir / "rollback-matrix-summary.json"
    matrix_summary = load_json_file(matrix_summary_path)
    records = matrix_summary.get("results")
    failures = []
    if not isinstance(records, list):
        raise ValueError(f"{matrix_summary_path} does not contain a results list")

    targets = [record.get("target") for record in records if isinstance(record, dict)]
    if sorted(targets) != sorted(EXPECTED_TARGETS):
        failures.append(
            f"rollback matrix results target set mismatch: expected {sorted(EXPECTED_TARGETS)}, got {sorted(targets)}"
        )
    if len(records) != 8:
        failures.append(f"expected 8 rollback matrix results, found {len(records)}")
    for record in records:
        if not isinstance(record, dict):
            failures.append(f"rollback matrix result is not an object: {record!r}")
            continue
        if record.get("status") != "passed":
            failures.append(f"rollback matrix record did not pass: {record}")
        evidence_dir = record.get("evidence_dir")
        if not evidence_dir or not Path(str(evidence_dir)).is_dir():
            failures.append(f"rollback matrix record has missing evidence_dir: {record}")
    return matrix_summary, failures


gate_failures: list[str] = []
prepared_summary: dict[str, Any] | None = None
try:
    resolved_input_kind, matrix_dir, prepared_summary = resolve_matrix_evidence_dir()
    matrix_summary, matrix_failures = validate_matrix_summary(matrix_dir)
    gate_failures.extend(matrix_failures)
except Exception as exc:
    resolved_input_kind = input_kind
    matrix_dir = input_dir
    prepared_summary = None
    matrix_summary = {"results": []}
    gate_failures.append(str(exc))

proof_results: list[dict[str, Any]] = []
records = matrix_summary.get("results") if isinstance(matrix_summary.get("results"), list) else []
for target in EXPECTED_TARGETS:
    record = next((item for item in records if isinstance(item, dict) and item.get("target") == target), None)
    if record is None:
        proof_results.append(
            {
                "target": target,
                "status": "failed",
                "failures": ["missing rollback matrix record"],
                "required_artifacts": [],
                "assertion_checks": [],
            }
        )
        continue
    evidence_dir = Path(str(record.get("evidence_dir") or ""))
    validator = ProofValidator(SPECS[target], evidence_dir)
    proof_results.append(validator.validate())

if prepared_summary is not None:
    prepared_count = prepared_summary.get("matrix_passed_entries")
    if prepared_count != 8:
        gate_failures.append(f"prepared rollback matrix summary expected 8 passing entries, found {prepared_count}")

failed_proofs = [proof for proof in proof_results if proof.get("status") != "passed"]
overall_status = "passed" if not gate_failures and not failed_proofs else "failed"

payload = {
    "run_id": run_id,
    "status": overall_status,
    "gate_evidence_dir": str(gate_evidence_dir),
    "input_dir": str(input_dir),
    "input_kind": resolved_input_kind,
    "prepared_rollback_matrix_summary": str(input_dir / "prepared-rollback-matrix-summary.json") if prepared_summary is not None else None,
    "matrix_evidence_dir": str(matrix_dir),
    "matrix_summary": str(matrix_dir / "rollback-matrix-summary.json"),
    "gate_failures": gate_failures,
    "proofs": proof_results,
}

with summary_path.open("w", encoding="utf-8") as handle:
    json.dump(payload, handle, indent=2, sort_keys=True)
    handle.write("\n")

if overall_status != "passed":
    print(f"rollback evidence gate failed; summary: {summary_path}", file=sys.stderr)
    for failure in gate_failures:
        print(f"gate failure: {failure}", file=sys.stderr)
    for proof in failed_proofs:
        print(f"proof failure: {proof.get('target')} evidence={proof.get('evidence_dir')}", file=sys.stderr)
        for failure in proof.get("failures", [])[:8]:
            print(f"  - {failure}", file=sys.stderr)
    raise SystemExit(1)
PY
}

main() {
  parse_args "$@"
  log "rollback evidence gate dir: $EVIDENCE_DIR"

  need python3

  if [ -z "$INPUT_DIR" ]; then
    need docker
    if ! docker info >>"$HOST_LOG" 2>&1; then
      log "Docker is required for this target and is not available or not running."
      exit 1
    fi
    run_prepared_rollback_matrix
  else
    log "using supplied rollback evidence input: $INPUT_DIR kind=$INPUT_KIND"
  fi

  validate_evidence

  trap - EXIT
  printf 'linux_native_package_rollback_evidence_gate passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
