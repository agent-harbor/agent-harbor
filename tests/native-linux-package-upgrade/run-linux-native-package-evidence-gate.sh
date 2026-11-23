#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-evidence-gate/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
PREPARED_MATRIX_LOG="$EVIDENCE_DIR/prepared-matrix.log"
SUMMARY_JSON="$EVIDENCE_DIR/evidence-gate-summary.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

INPUT_DIR=${AH_NATIVE_LINUX_PACKAGE_EVIDENCE_INPUT_DIR:-}
INPUT_KIND=auto
FAILED_LOG=""

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'linux_native_package_evidence_gate failed\n' >&2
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
usage: run-linux-native-package-evidence-gate.sh [--prepared-matrix-evidence-dir DIR | --matrix-evidence-dir DIR]

Without an input directory, runs the prepared Linux native package matrix and
validates the fresh nested proof evidence. AH_NATIVE_LINUX_PACKAGE_EVIDENCE_INPUT_DIR
may point at an existing prepared-matrix or raw matrix evidence directory for
local triage.
EOF
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --prepared-matrix-evidence-dir)
      [ "$#" -ge 2 ] || {
        usage >&2
        exit 2
      }
      INPUT_DIR=$2
      INPUT_KIND=prepared
      shift 2
      ;;
    --matrix-evidence-dir)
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

run_prepared_matrix() {
  log "running prepared Linux native package matrix"
  FAILED_LOG="$PREPARED_MATRIX_LOG"
  "$SCRIPT_DIR/run-linux-native-package-prepared-matrix.sh" >"$PREPARED_MATRIX_LOG" 2>&1

  INPUT_DIR=$(parse_line_value "evidence: " "$PREPARED_MATRIX_LOG")
  INPUT_KIND=prepared
  if [ -z "$INPUT_DIR" ]; then
    printf 'prepared matrix did not print an evidence line\n' >>"$PREPARED_MATRIX_LOG"
    exit 1
  fi
  log "prepared matrix evidence dir: $INPUT_DIR"
}

validate_evidence() {
  log "validating nested package proof evidence from $INPUT_DIR"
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
    "test-native-linux-deb-upgrade",
    "test-native-linux-rpm-upgrade",
    "test-native-linux-apk-upgrade",
    "test-native-linux-pacman-upgrade",
    "test-native-linux-deb-ai-tools-upgrade",
    "test-native-linux-rpm-ai-tools-upgrade",
    "test-native-linux-apk-ai-tools-upgrade",
    "test-native-linux-pacman-ai-tools-upgrade",
]


@dataclass(frozen=True)
class ProofSpec:
    target: str
    family: str
    package_manager_assertion: str
    core_survival_assertion: str | None = None
    ai_survival_assertion: str | None = None
    ai_tools: bool = False


SPECS = {
    "test-native-linux-deb-upgrade": ProofSpec(
        "test-native-linux-deb-upgrade",
        "deb",
        "deb_install_and_upgrade_used_apt",
        core_survival_assertion="old_runner_survived_apt_upgrade",
    ),
    "test-native-linux-rpm-upgrade": ProofSpec(
        "test-native-linux-rpm-upgrade",
        "rpm",
        "rpm_install_and_upgrade_used_dnf",
        core_survival_assertion="old_runner_survived_dnf_upgrade",
    ),
    "test-native-linux-apk-upgrade": ProofSpec(
        "test-native-linux-apk-upgrade",
        "apk",
        "apk_install_and_upgrade_used_apk_add",
        core_survival_assertion="old_runner_survived_apk_upgrade",
    ),
    "test-native-linux-pacman-upgrade": ProofSpec(
        "test-native-linux-pacman-upgrade",
        "pacman",
        "pacman_install_and_upgrade_used_pacman_u",
        core_survival_assertion="old_runner_survived_pacman_upgrade",
    ),
    "test-native-linux-deb-ai-tools-upgrade": ProofSpec(
        "test-native-linux-deb-ai-tools-upgrade",
        "deb",
        "deb_install_and_upgrade_used_apt",
        ai_survival_assertion="old_ai_tool_survived_apt_upgrade",
        ai_tools=True,
    ),
    "test-native-linux-rpm-ai-tools-upgrade": ProofSpec(
        "test-native-linux-rpm-ai-tools-upgrade",
        "rpm",
        "rpm_install_and_upgrade_used_dnf",
        ai_survival_assertion="old_ai_tool_survived_dnf_upgrade",
        ai_tools=True,
    ),
    "test-native-linux-apk-ai-tools-upgrade": ProofSpec(
        "test-native-linux-apk-ai-tools-upgrade",
        "apk",
        "apk_install_and_upgrade_used_apk_add",
        ai_survival_assertion="old_ai_tool_survived_apk_upgrade",
        ai_tools=True,
    ),
    "test-native-linux-pacman-ai-tools-upgrade": ProofSpec(
        "test-native-linux-pacman-ai-tools-upgrade",
        "pacman",
        "pacman_install_and_upgrade_used_pacman_u",
        ai_survival_assertion="old_ai_tool_survived_pacman_upgrade",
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

    def require_any_file(self, label: str, relatives: list[str]) -> Path | None:
        matches = [self.evidence_dir / relative for relative in relatives if (self.evidence_dir / relative).is_file()]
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
            text = path.read_text(encoding="utf-8")
        except Exception as exc:
            self.failures.append(f"could not read {relative}: {exc}")
            return
        self.check(f"{relative} contains {needle}", needle in text)

    def require_text_not_contains(self, relative: str, needle: str) -> None:
        path = self.evidence_dir / relative
        if not path.is_file():
            return
        text = path.read_text(encoding="utf-8", errors="replace")
        self.check(f"{relative} does not contain {needle}", needle not in text)

    def validate(self) -> dict[str, Any]:
        self.require_file("host.log", nonempty=True)
        self.require_file("docker.log", nonempty=True)
        self.require_file("versions.txt", nonempty=True)
        self.require_file("packages.txt", nonempty=True)
        self.require_file("build-portable-binaries.log", nonempty=True)
        self.require_file("current.json", nonempty=True)
        self.require_file("activation-store.tree", nonempty=True)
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
        self.check(
            "version_n_plus_one is present",
            bool(self.version_n_plus_one),
            self.version_n_plus_one,
        )
        self.check(
            "version_n and version_n_plus_one differ",
            bool(self.version_n and self.version_n_plus_one and self.version_n != self.version_n_plus_one),
            {"version_n": self.version_n, "version_n_plus_one": self.version_n_plus_one},
        )

        self.validate_package_build_artifacts()
        self.validate_package_manager_artifacts()
        self.validate_activation_artifacts(old_root, new_root)
        if self.spec.ai_tools:
            self.validate_ai_tools_artifacts(old_root, new_root)
        else:
            self.validate_core_runner_artifacts(old_root, new_root)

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
        versions = [self.version_n, self.version_n_plus_one]
        # agent-harbor depends on both components at its own version, so
        # every harness builds the three (BPP-M2p, PKG-AREQ10).
        packages = ["agent-harbor-fs", "agent-harbor-ai-tools", "agent-harbor"]
        for package in packages:
            for version in versions:
                if version:
                    self.require_file(f"build-{package}-{version}.log", nonempty=True)
                    self.require_file(f"{package}-{version}.nfpm.yaml", nonempty=True)

        if self.spec.family == "pacman":
            self.require_file("agent-harbor.INSTALL", nonempty=True)
            self.require_file("agent-harbor.pkg-files.txt", nonempty=True)
            self.require_log_pair("pacman-files")
            if self.spec.ai_tools:
                self.require_file("agent-harbor-ai-tools.INSTALL", nonempty=True)
                self.require_file("agent-harbor-ai-tools.pkg-files.txt", nonempty=True)

    def validate_package_manager_artifacts(self) -> None:
        versions = [self.version_n, self.version_n_plus_one]
        if self.spec.family == "deb":
            self.require_log_pair("apt-update")
            self.require_log_pair("apt-prereqs")
            for version in versions:
                if version:
                    self.require_log_pair(f"apt-install-{version}")
            self.require_log_pair("dpkg-query")
        elif self.spec.family == "rpm":
            self.require_log_pair("dnf-prereqs")
            for version in versions:
                if version:
                    self.require_log_pair(f"dnf-install-{version}")
            self.require_log_pair("rpm-query")
        elif self.spec.family == "apk":
            self.require_file("apk-bootstrap.log", nonempty=True)
            self.require_log_pair("apk-prereqs")
            for version in versions:
                if version:
                    self.require_log_pair(f"apk-add-{version}")
            self.require_log_pair("apk-query")
        elif self.spec.family == "pacman":
            self.require_file("pacman.log", nonempty=True)
            self.require_log_pair("pacman-prereqs")
            for version in versions:
                if version:
                    self.require_log_pair(f"pacman-install-{version}")
            self.require_log_pair("pacman-query")

        self.check(
            f"{self.spec.package_manager_assertion} is true",
            self.assertions.get(self.spec.package_manager_assertion) is True,
            self.assertions.get(self.spec.package_manager_assertion),
        )

    def validate_activation_artifacts(self, old_root: str, new_root: str) -> None:
        current = self.load_json("current.json")
        self.check("current.json points at version N+1 root", current.get("root") == new_root, current)
        current_version = (
            current.get("source", {})
            .get("activation_store_version", {})
            .get("version")
        )
        self.check(
            "current.json records version N+1 metadata",
            current_version == self.version_n_plus_one,
            current_version,
        )

        daemon_suffix = "ai-tools-upgrade" if self.spec.ai_tools else "upgrade"
        self.require_log_pair(f"daemon-{self.version_n}")
        self.require_file(f"daemon-before-{daemon_suffix}.proc-exe.txt", nonempty=True)
        self.require_file(f"daemon-after-{daemon_suffix}.proc-exe.txt", nonempty=True)
        self.require_text_contains(f"daemon-before-{daemon_suffix}.proc-exe.txt", old_root)
        self.require_text_contains(f"daemon-after-{daemon_suffix}.proc-exe.txt", new_root)
        self.require_any_file(
            "daemon PID evidence",
            [
                "daemon.pid.json",
                f"daemon-{self.version_n_plus_one}.live-reference.json",
            ],
        )

        live_reference_files = self.require_dir_with_json("live-references")
        daemon_refs = []
        for file in live_reference_files:
            try:
                with file.open("r", encoding="utf-8") as handle:
                    ref = json.load(handle)
            except Exception:
                continue
            if ref.get("kind") == "daemon":
                daemon_refs.append(ref)
        self.check("live-reference snapshot contains daemon reference", bool(daemon_refs), daemon_refs)
        self.require_text_contains("activation-store.tree", new_root)
        self.require_text_not_contains("activation-store.tree", f"{old_root}\n")

        before = self.assertions.get("daemon_pid_before")
        after = self.assertions.get("daemon_pid_after")
        self.check("daemon_pid_before is a positive integer", isinstance(before, int) and before > 0, before)
        self.check("daemon_pid_after is a positive integer", isinstance(after, int) and after > 0, after)
        self.check("daemon PID advanced across upgrade", isinstance(before, int) and isinstance(after, int) and before != after, {"before": before, "after": after})
        if not self.spec.ai_tools:
            self.check(
                "daemon_handoff_observed is true",
                self.assertions.get("daemon_handoff_observed") is True,
                self.assertions.get("daemon_handoff_observed"),
            )
        self.check(
            "cleanup_refused_live_old_runner is true",
            self.assertions.get("cleanup_refused_live_old_runner") is True,
            self.assertions.get("cleanup_refused_live_old_runner"),
        )
        self.check(
            "cleanup_removed_old_after_runner_exit is true",
            self.assertions.get("cleanup_removed_old_after_runner_exit") is True,
            self.assertions.get("cleanup_removed_old_after_runner_exit"),
        )

    def validate_core_runner_artifacts(self, old_root: str, new_root: str) -> None:
        self.require_file("old.ahr", nonempty=True)
        self.require_file("new.ahr", nonempty=True)
        self.require_log_pair("old-runner")
        self.require_log_pair("new-runner")
        old_manifest = self.load_json("old-runner.manifest.json")
        new_manifest = self.load_json("new-runner.manifest.json")
        self.require_file("old-runner-before-upgrade.proc-exe.txt", nonempty=True)
        self.require_file("old-runner-after-upgrade.proc-exe.txt", nonempty=True)
        self.require_file("new-runner-after-upgrade.proc-exe.txt", nonempty=True)
        self.require_text_contains("old-runner-before-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("old-runner-after-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("new-runner-after-upgrade.proc-exe.txt", new_root)

        self.check(
            "old runner manifest payload root is version N",
            old_manifest.get("payload_root") == old_root,
            old_manifest,
        )
        self.check(
            "new runner manifest payload root is version N+1",
            new_manifest.get("payload_root") == new_root,
            new_manifest,
        )
        self.check(
            f"{self.spec.core_survival_assertion} is true",
            self.assertions.get(self.spec.core_survival_assertion or "") is True,
            self.assertions.get(self.spec.core_survival_assertion or ""),
        )
        self.check(
            "old_runner_payload_root assertion is version N",
            self.assertions.get("old_runner_payload_root") == old_root,
            self.assertions.get("old_runner_payload_root"),
        )
        self.check(
            "new_runner_payload_root assertion is version N+1",
            self.assertions.get("new_runner_payload_root") == new_root,
            self.assertions.get("new_runner_payload_root"),
        )

    def validate_ai_tools_artifacts(self, old_root: str, new_root: str) -> None:
        self.require_file("old-ai-tool-runner.ahr", nonempty=True)
        self.require_log_pair("old-ai-tool-runner")
        old_manifest = self.load_json("old-ai-tool-runner.manifest.json")
        self.require_file("old-ai-tool-runner-before-upgrade.proc-exe.txt", nonempty=True)
        self.require_file("old-ai-tool-runner-after-upgrade.proc-exe.txt", nonempty=True)
        self.require_file("old-codex.ready", nonempty=True)
        self.require_file("old-codex-before-upgrade.cmdline.txt", nonempty=True)
        self.require_file("old-codex-after-upgrade.cmdline.txt", nonempty=True)
        self.require_log_pair("codex-direct-n")
        self.require_log_pair("codex-direct-n-plus-one")

        self.require_text_contains("old-ai-tool-runner-before-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("old-ai-tool-runner-after-upgrade.proc-exe.txt", old_root)
        self.require_text_contains("old-codex.ready", f"version={self.version_n}")
        self.require_text_contains("old-codex.ready", f"argv0={old_root}/bin/codex")
        self.require_text_contains("old-codex.ready", f"runtime_root={old_root}")
        self.require_text_contains("old-codex-before-upgrade.cmdline.txt", f"{old_root}/bin/codex")
        self.require_text_contains("old-codex-after-upgrade.cmdline.txt", f"{old_root}/bin/codex")
        self.require_text_not_contains("old-codex-after-upgrade.cmdline.txt", f"/usr/lib/agent-harbor/pkg/{self.version_n}/bin/codex")
        self.require_text_contains("codex-direct-n.stdout.log", f"version={self.version_n}")
        self.require_text_contains("codex-direct-n.stdout.log", f"argv0={old_root}/bin/codex")
        self.require_text_contains("codex-direct-n-plus-one.stdout.log", f"version={self.version_n_plus_one}")
        self.require_text_contains("codex-direct-n-plus-one.stdout.log", f"argv0={new_root}/bin/codex")
        self.require_text_contains("activation-store.tree", f"{new_root}/bin/codex")
        self.require_text_contains("activation-store.tree", f"{new_root}/bin/codex-acp")
        self.require_text_contains("activation-store.tree", f"{new_root}/bin/claude-code-acp")

        self.check(
            "old AI-tool runner manifest payload root is version N",
            old_manifest.get("payload_root") == old_root,
            old_manifest,
        )
        self.check(
            f"{self.spec.ai_survival_assertion} is true",
            self.assertions.get(self.spec.ai_survival_assertion or "") is True,
            self.assertions.get(self.spec.ai_survival_assertion or ""),
        )
        for key in [
            "ai_tools_merged_into_activation_root",
            "stable_codex_launcher_used_activation_root_after_install",
            "stable_codex_launcher_used_activation_root_after_upgrade",
            "ai_tool_payloads_are_deterministic_shell_fixtures",
        ]:
            self.check(f"{key} is true", self.assertions.get(key) is True, self.assertions.get(key))
        self.check(
            "old_ai_tool_payload_root assertion is version N",
            self.assertions.get("old_ai_tool_payload_root") == old_root,
            self.assertions.get("old_ai_tool_payload_root"),
        )
        self.check(
            "new_ai_tool_payload_root assertion is version N+1",
            self.assertions.get("new_ai_tool_payload_root") == new_root,
            self.assertions.get("new_ai_tool_payload_root"),
        )


def load_json_file(path: Path) -> dict[str, Any]:
    with path.open("r", encoding="utf-8") as handle:
        payload = json.load(handle)
    if not isinstance(payload, dict):
        raise ValueError(f"{path} did not contain a JSON object")
    return payload


def resolve_matrix_evidence_dir() -> tuple[str, Path, dict[str, Any] | None]:
    if not input_dir.is_dir():
        raise ValueError(f"input evidence directory does not exist: {input_dir}")

    prepared_summary = input_dir / "prepared-matrix-summary.json"
    matrix_summary = input_dir / "matrix-summary.json"

    if input_kind == "prepared" or (input_kind == "auto" and prepared_summary.is_file()):
        summary = load_json_file(prepared_summary)
        matrix_dir = Path(str(summary.get("matrix_evidence_dir") or "")).resolve()
        if not matrix_dir.is_dir():
            raise ValueError(f"prepared matrix summary points at missing matrix_evidence_dir: {matrix_dir}")
        return "prepared", matrix_dir, summary

    if input_kind == "matrix" or (input_kind == "auto" and matrix_summary.is_file()):
        return "matrix", input_dir, None

    raise ValueError(
        f"input evidence directory is neither a prepared matrix nor raw matrix evidence dir: {input_dir}"
    )


def validate_matrix_summary(matrix_dir: Path) -> tuple[dict[str, Any], list[str]]:
    matrix_summary_path = matrix_dir / "matrix-summary.json"
    matrix_summary = load_json_file(matrix_summary_path)
    records = matrix_summary.get("results")
    failures = []
    if not isinstance(records, list):
        raise ValueError(f"{matrix_summary_path} does not contain a results list")

    targets = [record.get("target") for record in records if isinstance(record, dict)]
    if sorted(targets) != sorted(EXPECTED_TARGETS):
        failures.append(
            f"matrix results target set mismatch: expected {sorted(EXPECTED_TARGETS)}, got {sorted(targets)}"
        )
    if len(records) != 8:
        failures.append(f"expected 8 matrix results, found {len(records)}")
    for record in records:
        if not isinstance(record, dict):
            failures.append(f"matrix result is not an object: {record!r}")
            continue
        if record.get("status") != "passed":
            failures.append(f"matrix record did not pass: {record}")
        evidence_dir = record.get("evidence_dir")
        if not evidence_dir or not Path(str(evidence_dir)).is_dir():
            failures.append(f"matrix record has missing evidence_dir: {record}")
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
                "failures": ["missing matrix record"],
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
        gate_failures.append(f"prepared matrix summary expected 8 passing entries, found {prepared_count}")

failed_proofs = [proof for proof in proof_results if proof.get("status") != "passed"]
overall_status = "passed" if not gate_failures and not failed_proofs else "failed"

payload = {
    "run_id": run_id,
    "status": overall_status,
    "gate_evidence_dir": str(gate_evidence_dir),
    "input_dir": str(input_dir),
    "input_kind": resolved_input_kind,
    "prepared_matrix_summary": str(input_dir / "prepared-matrix-summary.json") if prepared_summary is not None else None,
    "matrix_evidence_dir": str(matrix_dir),
    "matrix_summary": str(matrix_dir / "matrix-summary.json"),
    "gate_failures": gate_failures,
    "proofs": proof_results,
}

with summary_path.open("w", encoding="utf-8") as handle:
    json.dump(payload, handle, indent=2, sort_keys=True)
    handle.write("\n")

if overall_status != "passed":
    print(f"evidence gate failed; summary: {summary_path}", file=sys.stderr)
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
  log "evidence gate dir: $EVIDENCE_DIR"

  need docker
  need python3

  if ! docker info >>"$HOST_LOG" 2>&1; then
    log "Docker is required for this target and is not available or not running."
    exit 1
  fi

  if [ -z "$INPUT_DIR" ]; then
    run_prepared_matrix
  else
    log "using supplied evidence input: $INPUT_DIR kind=$INPUT_KIND"
  fi

  validate_evidence

  trap - EXIT
  printf 'linux_native_package_evidence_gate passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
