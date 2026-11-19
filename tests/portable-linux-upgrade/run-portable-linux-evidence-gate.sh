#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/portable-linux-evidence-gate/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
PORTABLE_LOG="$EVIDENCE_DIR/portable-tarball-proof.log"
SUMMARY_JSON="$EVIDENCE_DIR/portable-linux-evidence-gate-summary.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

PORTABLE_DIR=${AH_PORTABLE_LINUX_EVIDENCE_GATE_TARBALL_DIR:-}
PORTABLE_SOURCE=auto
FAILED_LOG=

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'portable_linux_evidence_gate failed\n' >&2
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
usage: run-portable-linux-evidence-gate.sh [OPTIONS]

Without an input directory, runs the fresh Linux Docker-backed portable
tarball upgrade proof, then validates its evidence directory.

Options:
  --portable-tarball-evidence-dir DIR   Validate an existing portable tarball proof.
  -h, --help                            Show this help text.

Environment equivalents:
  AH_PORTABLE_LINUX_EVIDENCE_GATE_TARBALL_DIR
EOF
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --portable-tarball-evidence-dir)
      [ "$#" -ge 2 ] || {
        usage >&2
        exit 2
      }
      PORTABLE_DIR=$2
      PORTABLE_SOURCE=existing
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      exit 2
      ;;
    esac
  done

  if [ "$PORTABLE_SOURCE" = auto ] && [ -n "$PORTABLE_DIR" ]; then
    PORTABLE_SOURCE=existing
  fi
}

parse_line_value() {
  local prefix=$1
  local log_file=$2
  awk -v prefix="$prefix" 'index($0, prefix) == 1 { value = substr($0, length(prefix) + 1) } END { if (value != "") print value }' "$log_file"
}

run_portable_tarball_proof() {
  log "running fresh portable tarball proof"
  FAILED_LOG="$PORTABLE_LOG"
  "$SCRIPT_DIR/run-portable-tarball-upgrade-test.sh" >"$PORTABLE_LOG" 2>&1
  PORTABLE_DIR=$(parse_line_value "evidence: " "$PORTABLE_LOG")
  PORTABLE_SOURCE=fresh
  if [ -z "$PORTABLE_DIR" ]; then
    printf 'portable tarball proof did not print an evidence line\n' >>"$PORTABLE_LOG"
    exit 1
  fi
  log "portable tarball evidence dir: $PORTABLE_DIR"
}

validate_evidence() {
  log "validating portable tarball nested proof evidence"
  FAILED_LOG="$HOST_LOG"
  python3 - \
    "$SUMMARY_JSON" \
    "$run_id" \
    "$EVIDENCE_DIR" \
    "$PORTABLE_DIR" \
    "$PORTABLE_SOURCE" <<'PY'
import json
import sys
from pathlib import Path
from typing import Any

summary_path = Path(sys.argv[1])
run_id = sys.argv[2]
gate_evidence_dir = Path(sys.argv[3]).resolve()
portable_dir = Path(sys.argv[4]).resolve()
portable_source = sys.argv[5]


class ProofValidator:
    def __init__(self, name: str, evidence_dir: Path, source: str) -> None:
        self.name = name
        self.evidence_dir = evidence_dir
        self.source = source
        self.artifacts: list[dict[str, Any]] = []
        self.checks: list[dict[str, Any]] = []
        self.failures: list[str] = []
        self.assertions: dict[str, Any] = {}

    def record_artifact(self, relative: str, kind: str, present: bool, **extra: Any) -> None:
        entry: dict[str, Any] = {
            "path": relative,
            "kind": kind,
            "required": True,
            "present": present,
            "status": "passed" if present else "failed",
        }
        entry.update(extra)
        self.artifacts.append(entry)

    def require_file(self, relative: str, *, nonempty: bool = False) -> Path:
        path = self.evidence_dir / relative
        present = path.is_file()
        size = path.stat().st_size if present else None
        ok = present and (not nonempty or bool(size))
        self.record_artifact(
            relative,
            "file",
            present,
            bytes=size,
            nonempty_required=nonempty,
            status="passed" if ok else "failed",
        )
        if not ok:
            if present:
                self.failures.append(f"{relative} is empty")
            else:
                self.failures.append(f"missing file {relative}")
        return path

    def require_dir_with_json(self, relative: str) -> list[Path]:
        path = self.evidence_dir / relative
        present = path.is_dir()
        files = sorted(path.glob("*.json")) if present else []
        ok = bool(files)
        self.record_artifact(
            relative,
            "directory",
            present,
            json_files=len(files),
            status="passed" if ok else "failed",
        )
        if not ok:
            if present:
                self.failures.append(f"{relative} does not contain JSON evidence")
            else:
                self.failures.append(f"missing directory {relative}")
        return files

    def read_text(self, relative: str, *, nonempty: bool = False) -> str:
        path = self.require_file(relative, nonempty=nonempty)
        try:
            return path.read_text()
        except OSError as exc:
            self.failures.append(f"cannot read {relative}: {exc}")
            return ""

    def read_json(self, relative: str) -> dict[str, Any]:
        path = self.require_file(relative, nonempty=True)
        try:
            value = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError) as exc:
            self.failures.append(f"cannot parse JSON {relative}: {exc}")
            return {}
        if not isinstance(value, dict):
            self.failures.append(f"{relative} is not a JSON object")
            return {}
        return value

    def load_assertions(self) -> None:
        self.assertions = self.read_json("assertions.json")

    def check(self, name: str, passed: bool, detail: str = "") -> None:
        self.checks.append(
            {
                "name": name,
                "status": "passed" if passed else "failed",
                "detail": detail,
            }
        )
        if not passed:
            self.failures.append(f"{name} failed: {detail}")

    def assertion_is_true(self, key: str) -> None:
        self.check(f"assertions.{key}", self.assertions.get(key) is True, repr(self.assertions.get(key)))

    def assertion_ints_differ(self, left: str, right: str) -> None:
        left_value = self.assertions.get(left)
        right_value = self.assertions.get(right)
        self.check(
            f"assertions.{left}_differs_from_{right}",
            isinstance(left_value, int) and isinstance(right_value, int) and left_value != right_value,
            f"{left}={left_value!r} {right}={right_value!r}",
        )

    def check_versions_and_roots(self, old_key: str, new_key: str) -> tuple[str, str, str, str]:
        version_n = str(self.assertions.get("version_n", ""))
        version_n_plus_one = str(self.assertions.get("version_n_plus_one", ""))
        old_root = str(self.assertions.get(old_key, ""))
        new_root = str(self.assertions.get(new_key, ""))
        self.check("versions_present", bool(version_n and version_n_plus_one), f"N={version_n!r} N+1={version_n_plus_one!r}")
        self.check("versions_are_distinct", bool(version_n and version_n_plus_one and version_n != version_n_plus_one), f"N={version_n!r} N+1={version_n_plus_one!r}")
        self.check("old_root_mentions_version_n", bool(version_n and version_n in old_root), old_root)
        self.check("new_root_mentions_version_n_plus_one", bool(version_n_plus_one and version_n_plus_one in new_root), new_root)
        self.check("old_and_new_roots_are_distinct", bool(old_root and new_root and old_root != new_root), f"old={old_root!r} new={new_root!r}")
        return version_n, version_n_plus_one, old_root, new_root

    def check_manifest_root(self, relative: str, expected_root: str, session_contains: str) -> None:
        manifest = self.read_json(relative)
        self.check(f"{relative}.payload_root", manifest.get("payload_root") == expected_root, repr(manifest.get("payload_root")))
        self.check(
            f"{relative}.runtime_root_pin",
            manifest.get("runtime_root_pin", {}).get("status") == "pinned",
            repr(manifest.get("runtime_root_pin")),
        )
        self.check(
            f"{relative}.session_id",
            session_contains in str(manifest.get("session_id", "")),
            repr(manifest.get("session_id")),
        )

    def check_current_root(self, relative: str, expected_root: str, expected_channel: str) -> None:
        current = self.read_json(relative)
        self.check(f"{relative}.root", current.get("root") == expected_root, repr(current.get("root")))
        metadata = current.get("metadata", {})
        source = current.get("source", {}).get("immutable_package_root", {})
        self.check(f"{relative}.metadata.installed_version_dir", metadata.get("installed_version_dir") == expected_root, repr(metadata))
        self.check(f"{relative}.metadata.storage_mode", metadata.get("storage_mode") == "external-immutable", repr(metadata))
        self.check(f"{relative}.channel", source.get("channel") == expected_channel, repr(source))

    def check_cleanup_evidence(self) -> None:
        self.read_text("cleanup-refusal.stdout.log")
        refusal_stderr = self.read_text("cleanup-refusal.stderr.log", nonempty=True)
        status_text = self.read_text("cleanup-refusal.status", nonempty=True).strip()
        try:
            status = int(status_text)
        except ValueError:
            status = 0
        self.check("cleanup_refusal_status_nonzero", status != 0, status_text)
        self.check("cleanup_refusal_names_installed_root", "refusing to clean installed version root" in refusal_stderr, "cleanup-refusal.stderr.log")
        self.check("cleanup_refusal_names_runner_blocker", "kind: runner" in refusal_stderr, "cleanup-refusal.stderr.log")
        cleanup_stdout = self.read_text("cleanup-not-managed.stdout.log", nonempty=True)
        self.read_text("cleanup-not-managed.stderr.log")
        self.check("cleanup_not_managed_reported", "not managed by the activation store" in cleanup_stdout, "cleanup-not-managed.stdout.log")
        self.check("cleanup_not_managed_no_files_removed", "no files were removed" in cleanup_stdout, "cleanup-not-managed.stdout.log")
        self.assertion_is_true("cleanup_reported_external_root_not_managed")
        self.assertion_is_true("old_user_owned_root_still_exists")
        self.assertion_is_true("cleanup_refused_live_old_runner")

    def result(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "source": self.source,
            "evidence_dir": str(self.evidence_dir),
            "status": "passed" if not self.failures else "failed",
            "artifacts": self.artifacts,
            "checks": self.checks,
            "failures": self.failures,
        }


def validate_portable_tarball() -> ProofValidator:
    validator = ProofValidator("portable_tarball_upgrade", portable_dir, portable_source)
    validator.require_file("host.log", nonempty=True)
    validator.require_file("build-portable-binaries.log", nonempty=True)
    validator.require_file("tarballs.log", nonempty=True)
    validator.require_file("tarballs.txt", nonempty=True)
    validator.require_file("docker.log", nonempty=True)
    validator.require_file("launcher-contract.log", nonempty=True)
    validator.require_file("versions.txt", nonempty=True)
    validator.require_file("activation-store.tree", nonempty=True)
    validator.require_file("extracted-payloads.tree", nonempty=True)
    validator.require_file("current.json", nonempty=True)
    validator.require_file("daemon.pid.json", nonempty=True)
    validator.require_file("daemon-before-upgrade.proc-exe.txt", nonempty=True)
    validator.require_file("daemon-after-upgrade.proc-exe.txt", nonempty=True)
    validator.require_file("old-runner-before-upgrade.proc-exe.txt", nonempty=True)
    validator.require_file("old-runner-after-upgrade.proc-exe.txt", nonempty=True)
    validator.require_file("new-runner-after-upgrade.proc-exe.txt", nonempty=True)
    validator.require_file("old.ahr", nonempty=True)
    validator.require_file("new.ahr", nonempty=True)
    validator.require_dir_with_json("live-references")
    validator.load_assertions()

    validator.assertion_is_true("portable_tarballs_extracted_side_by_side")
    validator.assertion_is_true("stable_launcher_used_for_daemon_and_runners")
    validator.assertion_is_true("old_runner_survived_activation")
    validator.assertion_is_true("daemon_handoff_observed")
    version_n, version_n_plus_one, old_root, new_root = validator.check_versions_and_roots("old_runner_payload_root", "new_runner_payload_root")
    validator.assertion_ints_differ("daemon_pid_before", "daemon_pid_after")
    validator.check_manifest_root("old-runner.manifest.json", old_root, "old-portable-upgrade-session")
    validator.check_manifest_root("new-runner.manifest.json", new_root, "new-portable-upgrade-session")
    validator.check_current_root("current.json", new_root, "portable-linux")
    daemon_pid = validator.read_json("daemon.pid.json")
    validator.check("daemon.pid.version_is_n_plus_one", version_n_plus_one in str(daemon_pid.get("version", "")), repr(daemon_pid.get("version")))
    validator.check_cleanup_evidence()
    validator.check("portable_versions_recorded", bool(version_n and version_n_plus_one), "versions from assertions")
    return validator


# The gate validated three Linux AppImage proofs as well until 2026-11-18,
# when the hot-upgrade Linux AppImage activation channel was retired (BPP-M2n
# in milestones/2026-11-02-Background-Process-Packaging.milestones.org). The
# portable tarball proof is the only nested proof left.
validators = [
    validate_portable_tarball(),
]

summary = {
    "schema": "agent-harbor.portable-linux-evidence-gate.v1",
    "run_id": run_id,
    "gate_evidence_dir": str(gate_evidence_dir),
    "limits": [
        "Linux Docker portable tarball proof only",
        "does not claim Incus or VM restore",
        "does not claim macOS or Windows",
        "does not claim real adapter sessions",
        "does not claim non-Docker portable gates",
        "does not claim full release gates",
    ],
    "proofs": [validator.result() for validator in validators],
}
summary["status"] = "passed" if all(not validator.failures for validator in validators) else "failed"
summary_path.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")

if summary["status"] != "passed":
    for validator in validators:
        for failure in validator.failures:
            print(f"{validator.name}: {failure}", file=sys.stderr)
    raise SystemExit(1)
PY
}

main() {
  log "repo_root=$REPO_ROOT"
  log "evidence_dir=$EVIDENCE_DIR"
  parse_args "$@"

  need python3

  if [ -z "$PORTABLE_DIR" ]; then
    run_portable_tarball_proof
  fi

  log "portable_source=$PORTABLE_SOURCE portable_dir=$PORTABLE_DIR"
  validate_evidence

  trap - EXIT
  printf 'portable_linux_evidence_gate passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
