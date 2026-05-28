#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
SCRIPT_PATH="$SCRIPT_DIR/run-linux-package-activation-gate.sh"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ] || [ "${AH_LINUX_PACKAGE_ACTIVATION_GATE_SUPPRESS_FAILURE_REPORT:-}" = "1" ]; then
    return
  fi

  printf 'linux_package_activation_gate failed\n' >&2
  printf 'evidence: %s\n' "${EVIDENCE_DIR:-unknown}" >&2
  if [ -n "${HOST_LOG:-}" ] && [ -f "$HOST_LOG" ]; then
    printf 'host_log: %s (%s bytes)\n' "$HOST_LOG" "$(wc -c <"$HOST_LOG")" >&2
  fi
  if [ -n "${SUMMARY_JSON:-}" ] && [ -f "$SUMMARY_JSON" ]; then
    printf 'summary: %s (%s bytes)\n' "$SUMMARY_JSON" "$(wc -c <"$SUMMARY_JSON")" >&2
  fi
  if [ -n "${EVIDENCE_DIR:-}" ] && [ -d "$EVIDENCE_DIR" ]; then
    find "$EVIDENCE_DIR" -maxdepth 3 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
  fi
}

if [ "${1:-}" = "--self-test" ]; then
  self_test_run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
  self_test_dir="$REPO_ROOT/target/test-logs/linux-package-activation-gate-self-test/$self_test_run_id"
  mkdir -p "$self_test_dir"
  python3 - "$SCRIPT_PATH" "$REPO_ROOT" "$self_test_dir" <<'PY'
import copy
import datetime as dt
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

script = Path(sys.argv[1])
repo_root = Path(sys.argv[2])
self_test_dir = Path(sys.argv[3])
cases_dir = self_test_dir / "cases"
cases_dir.mkdir(parents=True, exist_ok=True)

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
POST_TAKEOVER_ROLLBACK_TARGETS = [
    "test-native-linux-deb-post-takeover-rollback-upgrade",
    "test-native-linux-rpm-post-takeover-rollback-upgrade",
    "test-native-linux-apk-post-takeover-rollback-upgrade",
    "test-native-linux-pacman-post-takeover-rollback-upgrade",
    "test-native-linux-deb-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade",
]

def now_run_id() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ") + "-selftest"


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def status_summary_path(output: subprocess.CompletedProcess[str]) -> Path | None:
    text = (output.stdout or "") + "\n" + (output.stderr or "")
    matches = re.findall(r"evidence: (.+)", text)
    if not matches:
        return None
    return Path(matches[-1].strip()) / "gate-summary.json"


def base_args(fixtures: dict[str, Path]) -> list[str]:
    return [
        "--native-upgrade-evidence-dir",
        str(fixtures["native_upgrade"]),
        "--native-rollback-evidence-dir",
        str(fixtures["native_rollback"]),
        "--native-post-takeover-rollback-evidence-dir",
        str(fixtures["native_post_takeover_rollback"]),
        "--portable-evidence-dir",
        str(fixtures["portable"]),
        "--prepared-capabilities-evidence-dir",
        str(fixtures["prepared_capabilities"]),
        "--prepared-docker-evidence-dir",
        str(fixtures["prepared_docker"]),
        "--prepared-incus-lifecycle-evidence-dir",
        str(fixtures["prepared_incus_lifecycle"]),
        "--prepared-incus-snapshot-evidence-dir",
        str(fixtures["prepared_incus_snapshot"]),
    ]


def run_gate(label: str, args: list[str], *, expect_success: bool, env_extra: dict[str, str] | None = None) -> dict[str, Any] | None:
    env = os.environ.copy()
    env["AH_LINUX_PACKAGE_ACTIVATION_GATE_SUPPRESS_FAILURE_REPORT"] = "1"
    if env_extra:
        env.update(env_extra)
    output = subprocess.run(
        [str(script), *args],
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=False,
        env=env,
    )
    case_log = self_test_dir / f"{label}.log"
    case_log.write_text(
        f"status={output.returncode}\nstdout=\n{output.stdout}\nstderr=\n{output.stderr}\n",
        encoding="utf-8",
    )
    if expect_success and output.returncode != 0:
        raise AssertionError(f"{label}: expected success, got {output.returncode}; log={case_log}")
    if not expect_success and output.returncode == 0:
        raise AssertionError(f"{label}: expected failure, got success; log={case_log}")

    summary_path = status_summary_path(output)
    if summary_path and summary_path.is_file():
        return read_json(summary_path)
    if expect_success:
        raise AssertionError(f"{label}: gate summary was not written; log={case_log}")
    return None


def make_native_summary(directory: Path, run_id: str, targets: list[str], summary_name: str, matrix_name: str, prepared_name: str) -> None:
    nested = directory / "nested"
    proofs = []
    for target in targets:
        proof_dir = nested / target
        proof_dir.mkdir(parents=True, exist_ok=True)
        proofs.append(
            {
                "target": target,
                "status": "passed",
                "evidence_dir": str(proof_dir),
                "failures": [],
                "required_artifacts": [],
                "assertion_checks": [],
            }
        )
    write_json(directory / matrix_name, {"results": [{"target": item["target"], "status": "passed", "evidence_dir": item["evidence_dir"]} for item in proofs]})
    write_json(directory / prepared_name, {"matrix_passed_entries": len(targets), "matrix_evidence_dir": str(directory)})
    key = "prepared_matrix_summary" if "rollback" not in summary_name else "prepared_rollback_matrix_summary"
    write_json(
        directory / summary_name,
        {
            "run_id": run_id,
            "status": "passed",
            "input_kind": "prepared",
            "input_dir": str(directory),
            "gate_failures": [],
            key: str(directory / prepared_name),
            "matrix_evidence_dir": str(directory),
            "matrix_summary": str(directory / matrix_name),
            "proofs": proofs,
        },
    )


def make_post_takeover_summary(directory: Path, run_id: str) -> None:
    nested = directory / "nested"
    proofs = []
    matrix_results = []
    for target in POST_TAKEOVER_ROLLBACK_TARGETS:
        proof_dir = nested / target
        proof_dir.mkdir(parents=True, exist_ok=True)
        proof = {
            "target": target,
            "status": "passed",
            "evidence_dir": str(proof_dir),
            "failures": [],
            "required_artifacts": [],
            "assertion_checks": [],
        }
        proofs.append(proof)
        matrix_results.append({"target": target, "status": "passed", "evidence_dir": str(proof_dir)})
    write_json(directory / "post-takeover-rollback-matrix-summary.json", {"run_id": run_id, "evidence_dir": str(directory), "results": matrix_results})
    write_json(
        directory / "post-takeover-rollback-evidence-gate-summary.json",
        {
            "run_id": run_id,
            "status": "passed",
            "gate_failures": [],
            "gate_evidence_dir": str(directory),
            "matrix_evidence_dir": str(directory),
            "matrix_summary": str(directory / "post-takeover-rollback-matrix-summary.json"),
            "proofs": proofs,
        },
    )


def make_good_fixtures(root: Path) -> dict[str, Path]:
    run_id = now_run_id()
    paths = {
        "native_upgrade": root / "native-upgrade" / run_id,
        "native_rollback": root / "native-rollback" / run_id,
        "native_post_takeover_rollback": root / "native-post-takeover-rollback" / run_id,
        "portable": root / "portable" / run_id,
        "prepared_capabilities": root / "prepared-capabilities" / run_id,
        "prepared_docker": root / "prepared-docker" / run_id,
        "prepared_incus_lifecycle": root / "prepared-incus-lifecycle" / run_id,
        "prepared_incus_snapshot": root / "prepared-incus-snapshot" / run_id,
    }
    for path in paths.values():
        path.mkdir(parents=True, exist_ok=True)

    make_native_summary(
        paths["native_upgrade"],
        run_id,
        UPGRADE_TARGETS,
        "evidence-gate-summary.json",
        "matrix-summary.json",
        "prepared-matrix-summary.json",
    )
    make_native_summary(
        paths["native_rollback"],
        run_id,
        ROLLBACK_TARGETS,
        "rollback-evidence-gate-summary.json",
        "rollback-matrix-summary.json",
        "prepared-rollback-matrix-summary.json",
    )
    make_post_takeover_summary(paths["native_post_takeover_rollback"], run_id)

    write_json(
        paths["portable"] / "portable-linux-evidence-gate-summary.json",
        {
            "schema": "agent-harbor.portable-linux-evidence-gate.v1",
            "run_id": run_id,
            "status": "passed",
            "limits": ["does not claim full release gates"],
            "proofs": [
                {"name": "portable_tarball_upgrade", "status": "passed", "artifacts": [], "checks": [], "failures": []},
                {"name": "appimage_upgrade", "status": "passed", "artifacts": [], "checks": [], "failures": []},
                {"name": "appimage_rollback", "status": "passed", "artifacts": [], "checks": [], "failures": []},
                {"name": "appimage_post_takeover_rollback", "status": "passed", "artifacts": [], "checks": [], "failures": []},
            ],
        },
    )

    capability_summary = {
        "docker": {"available": True, "evidence_refs": ["probes/docker-info.stdout.log"], "reasons": []},
        "incus": {"available": False, "evidence_refs": ["probes/incus-info.stderr.log"], "reasons": ["fixture unavailable"]},
        "qemu-vm": {"available": False, "evidence_refs": ["probes/qemu.stderr.log"], "reasons": ["fixture unavailable"]},
        "macos-ssh-host": {"available": False, "evidence_refs": ["probes/macos.stderr.log"], "reasons": ["fixture unavailable"]},
        "windows-ssh-host": {"available": False, "evidence_refs": ["probes/windows-ssh.stderr.log"], "reasons": ["fixture unavailable"]},
        "windows-winrm-host": {"available": False, "evidence_refs": ["probes/windows-winrm.stderr.log"], "reasons": ["fixture unavailable"]},
    }
    prepared_assertions = {
        "host_capabilities_probed": True,
        "unique_evidence_dir": True,
        "incus_available_uses_successful_daemon_probe": True,
        "unavailable_backends_recorded_with_reasons": True,
        "inventory_covers_required_backends": True,
        "base_artifact_schemes_validated": True,
        "selectors_are_exact_match": True,
        "quarantined_records_excluded": True,
        "duplicate_mutable_records_with_same_labels_have_distinct_ids": True,
        "malformed_records_fail_closed": True,
        "duplicate_mutable_resources_are_rejected": True,
        "runnable_claims_have_host_evidence": True,
        "runnable_claims_require_backend_capability": True,
        "does_not_run_restores_or_package_upgrades": True,
    }
    write_json(
        paths["prepared_capabilities"] / "prepared-guest-capabilities-summary.json",
        {
            "test_name": "prepared_guest_capability_inventory_contract_detects_backends_and_validates_pool",
            "status": "passed",
            "run_id": run_id,
            "evidence_dir": str(paths["prepared_capabilities"]),
            "capability_summary": capability_summary,
            "negative_fixtures": [{"name": "duplicate_mutable_resource", "status": "passed"}],
            "assertions": prepared_assertions,
            "failures": [],
        },
    )

    write_json(
        paths["prepared_docker"] / "assertions.json",
        {
            "status": "passed",
            "results": [
                {
                    "kind": kind,
                    "guest_id": f"docker-{kind}-{run_id}",
                    "image_tag": f"agent-harbor/native-linux-package-base:{kind}",
                    "fingerprint": f"{kind}-fingerprint",
                    "base_artifact_id": f"docker-image:agent-harbor/native-linux-package-base:{kind}@agent-harbor-fingerprint:{kind}",
                    "lease_status": 0,
                    "checks_passed": True,
                    "container_removed": True,
                }
                for kind in ["deb", "rpm", "apk", "pacman"]
            ],
            "archive_count": 4,
            "active_leases": [],
            "quarantine_records": [],
            "failures": [],
        },
    )

    incus_checks = {
        "daemon_reachable": True,
        "local_prepared_image_selected": True,
        "base_launched": True,
        "snapshot_created": True,
        "restore_removed_mutation": True,
        "disposable_clone_started": True,
        "guest_validation_passed": True,
        "cleanup_deleted_clone_base": True,
        "lease_archived": True,
        "no_active_leases_remain": True,
    }
    write_json(
        paths["prepared_incus_lifecycle"] / "assertions.json",
        {
            "status": "passed",
            "evidence_dir": str(paths["prepared_incus_lifecycle"]),
            "base_instance": "ah-prepared-incus-base-fixture",
            "clone_instance": "ah-prepared-incus-clone-fixture",
            "cleanup_completed_before_lease_release": True,
            "archive_records": [{"state": "released", "command_exit_status": 0}],
            "active_leases": [],
            "failures": [],
            "checks": incus_checks,
            **incus_checks,
        },
    )

    snapshot = paths["prepared_incus_snapshot"]
    write_json(
        snapshot / "prepare-record.json",
        {
            "status": "prepared",
            "run_id": run_id,
            "validation_requested": True,
            "keep_requested": False,
            "base_instance": "ah-prepared-incus-base-fixture",
            "snapshot_name": "prepared-snapshot-fixture",
            "clone_instance": "ah-prepared-incus-clone-fixture",
            "base_artifact_id": "incus-snapshot:default/ah-prepared-incus-base-fixture@prepared-snapshot-fixture",
            "resource_id": "incus-instance:ah-prepared-incus-base-fixture",
            "prepared_marker_path": "/var/lib/agent-harbor/prepared-incus-snapshot-marker.json",
            "metadata_keys": [
                "user.agent-harbor.source-image-fingerprint",
                "user.agent-harbor.recipe-fingerprint",
                "user.agent-harbor.recipe-hash",
                "user.agent-harbor.generated-at",
                "user.agent-harbor.base-artifact-id",
                "user.agent-harbor.evidence-dir",
                "user.agent-harbor.prepared-marker-path",
                "user.agent-harbor.run-id",
            ],
        },
    )
    write_json(snapshot / "prepare" / "prepared-marker.json", {"schema": "agent-harbor.prepared-incus-snapshot.marker.v1"})
    snapshot_checks = {
        "daemon_reachable": True,
        "env_file_loaded": True,
        "local_cached_image_recorded": True,
        "prepare_record_valid": True,
        "base_instance_exists_before_validation": True,
        "snapshot_exists_before_validation": True,
        "base_metadata_valid": True,
        "snapshot_metadata_valid": True,
        "lease_metadata_matched": True,
        "disposable_clone_started": True,
        "clone_metadata_valid": True,
        "guest_commands_passed": True,
        "prepared_marker_valid": True,
        "clone_deleted_before_lease_release": True,
        "no_active_leases_remain": True,
        "base_cleanup_matched_requested_mode": True,
    }
    snapshot_payload = {
        "status": "passed",
        "evidence_dir": str(snapshot),
        "validation_dir": str(snapshot / "validation"),
        "keep_base": False,
        "archive_records": [{"state": "released", "command_exit_status": 0}],
        "active_leases": [],
        "cleanup_completed_before_lease_release": True,
        "failures": [],
        "checks": snapshot_checks,
        **snapshot_checks,
    }
    write_json(snapshot / "validation" / "assertions.json", snapshot_payload)
    write_json(snapshot / "validation" / "validation-summary.json", snapshot_payload)
    return paths


def clone_fixtures(source: dict[str, Path], destination: Path) -> dict[str, Path]:
    shutil.copytree(source["native_upgrade"].parents[1], destination / "fixtures")
    copied_root = destination / "fixtures"
    run_id = source["native_upgrade"].name
    return {
        "native_upgrade": copied_root / "native-upgrade" / run_id,
        "native_rollback": copied_root / "native-rollback" / run_id,
        "native_post_takeover_rollback": copied_root / "native-post-takeover-rollback" / run_id,
        "portable": copied_root / "portable" / run_id,
        "prepared_capabilities": copied_root / "prepared-capabilities" / run_id,
        "prepared_docker": copied_root / "prepared-docker" / run_id,
        "prepared_incus_lifecycle": copied_root / "prepared-incus-lifecycle" / run_id,
        "prepared_incus_snapshot": copied_root / "prepared-incus-snapshot" / run_id,
    }


def print_failure_context(exc: BaseException) -> None:
    print("linux_package_activation_gate_self_test failed", file=sys.stderr)
    print(f"evidence: {self_test_dir}", file=sys.stderr)
    print(f"reason: {exc}", file=sys.stderr)
    for path in sorted(self_test_dir.rglob("*")):
        if path.is_file():
            print(f"log: {path} ({path.stat().st_size} bytes)", file=sys.stderr)


try:
    good = make_good_fixtures(cases_dir / "good")
    release_summary = run_gate("release-good", ["--mode", "release", *base_args(good)], expect_success=True)
    if not release_summary or release_summary.get("release_coverage") is not True:
        raise AssertionError("release-good did not claim release coverage")
    if {item["status"] for item in release_summary.get("items", [])} != {"passed"}:
        raise AssertionError("release-good did not pass every item")

    missing_args = base_args(good)
    portable_index = missing_args.index("--portable-evidence-dir")
    del missing_args[portable_index : portable_index + 2]
    run_gate("release-missing", ["--mode", "release", *missing_args], expect_success=False)

    missing_post_takeover_args = base_args(good)
    post_takeover_index = missing_post_takeover_args.index("--native-post-takeover-rollback-evidence-dir")
    del missing_post_takeover_args[post_takeover_index : post_takeover_index + 2]
    run_gate("release-missing-post-takeover", ["--mode", "release", *missing_post_takeover_args], expect_success=False)
    run_gate(
        "release-env-post-takeover",
        ["--mode", "release", *missing_post_takeover_args],
        expect_success=True,
        env_extra={"AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_POST_TAKEOVER_ROLLBACK_DIR": str(good["native_post_takeover_rollback"])},
    )

    failing = clone_fixtures(good, cases_dir / "failing")
    docker_assertions = failing["prepared_docker"] / "assertions.json"
    payload = read_json(docker_assertions)
    payload["status"] = "failed"
    payload["failures"] = ["fixture failure"]
    write_json(docker_assertions, payload)
    run_gate("release-failing", ["--mode", "release", *base_args(failing)], expect_success=False)

    failing_post_takeover = clone_fixtures(good, cases_dir / "failing-post-takeover")
    post_takeover_summary = failing_post_takeover["native_post_takeover_rollback"] / "post-takeover-rollback-evidence-gate-summary.json"
    payload = read_json(post_takeover_summary)
    payload["proofs"][4]["status"] = "failed"
    payload["proofs"][4]["failures"] = ["fixture post-takeover proof failure"]
    write_json(post_takeover_summary, payload)
    run_gate("release-failing-post-takeover", ["--mode", "release", *base_args(failing_post_takeover)], expect_success=False)

    malformed = clone_fixtures(good, cases_dir / "malformed")
    (malformed["portable"] / "portable-linux-evidence-gate-summary.json").write_text("{not-json\n", encoding="utf-8")
    run_gate("release-malformed", ["--mode", "release", *base_args(malformed)], expect_success=False)

    missing_appimage_post_takeover = clone_fixtures(good, cases_dir / "missing-appimage-post-takeover")
    portable_summary = missing_appimage_post_takeover["portable"] / "portable-linux-evidence-gate-summary.json"
    payload = read_json(portable_summary)
    payload["proofs"] = [proof for proof in payload["proofs"] if proof.get("name") != "appimage_post_takeover_rollback"]
    write_json(portable_summary, payload)
    run_gate("release-missing-appimage-post-takeover", ["--mode", "release", *base_args(missing_appimage_post_takeover)], expect_success=False)

    malformed_post_takeover = clone_fixtures(good, cases_dir / "malformed-post-takeover")
    (malformed_post_takeover["native_post_takeover_rollback"] / "post-takeover-rollback-evidence-gate-summary.json").write_text("{not-json\n", encoding="utf-8")
    run_gate("release-malformed-post-takeover", ["--mode", "release", *base_args(malformed_post_takeover)], expect_success=False)

    stale = clone_fixtures(good, cases_dir / "stale")
    native_summary = stale["native_upgrade"] / "evidence-gate-summary.json"
    payload = read_json(native_summary)
    payload["run_id"] = "19700101T000000Z-selftest"
    write_json(native_summary, payload)
    run_gate("release-stale", ["--mode", "release", *base_args(stale), "--max-age-hours", "1"], expect_success=False)

    stale_post_takeover = clone_fixtures(good, cases_dir / "stale-post-takeover")
    post_takeover_summary = stale_post_takeover["native_post_takeover_rollback"] / "post-takeover-rollback-evidence-gate-summary.json"
    payload = read_json(post_takeover_summary)
    payload["run_id"] = "19700101T000000Z-selftest"
    write_json(post_takeover_summary, payload)
    run_gate("release-stale-post-takeover", ["--mode", "release", *base_args(stale_post_takeover), "--max-age-hours", "1"], expect_success=False)

    unavailable = clone_fixtures(good, cases_dir / "unavailable")
    portable_summary = unavailable["portable"] / "portable-linux-evidence-gate-summary.json"
    payload = read_json(portable_summary)
    payload["status"] = "unavailable"
    write_json(portable_summary, payload)
    run_gate("release-unavailable", ["--mode", "release", *base_args(unavailable)], expect_success=False)

    wrong_producer = clone_fixtures(good, cases_dir / "wrong-producer")
    rollback_summary = wrong_producer["native_rollback"] / "rollback-evidence-gate-summary.json"
    payload = read_json(rollback_summary)
    for proof, target in zip(payload["proofs"], UPGRADE_TARGETS, strict=True):
        proof["target"] = target
    write_json(rollback_summary, payload)
    run_gate("release-wrong-producer", ["--mode", "release", *base_args(wrong_producer)], expect_success=False)

    wrong_post_takeover = clone_fixtures(good, cases_dir / "wrong-post-takeover-producer")
    post_takeover_summary = wrong_post_takeover["native_post_takeover_rollback"] / "post-takeover-rollback-evidence-gate-summary.json"
    payload = read_json(post_takeover_summary)
    for proof, target in zip(payload["proofs"], ROLLBACK_TARGETS, strict=True):
        proof["target"] = target
    write_json(post_takeover_summary, payload)
    run_gate("release-wrong-post-takeover-producer", ["--mode", "release", *base_args(wrong_post_takeover)], expect_success=False)

    capability_fixture = self_test_dir / "developer-capabilities.json"
    write_json(
        capability_fixture,
        {
            "linux": {"available": True, "reasons": [], "evidence_refs": [], "source": "fixture"},
            "python3": {"available": True, "reasons": [], "evidence_refs": [], "source": "fixture"},
            "docker": {"available": False, "reasons": ["fixture docker unavailable"], "evidence_refs": [], "source": "fixture"},
            "incus": {"available": False, "reasons": ["fixture incus unavailable"], "evidence_refs": [], "source": "fixture"},
        },
    )
    developer_summary = run_gate(
        "developer-unavailable",
        ["--mode", "developer", "--host-capability-fixture", str(capability_fixture)],
        expect_success=True,
    )
    if not developer_summary or developer_summary.get("release_coverage") is not False:
        raise AssertionError("developer mode must not claim release coverage")
    by_name = {item["name"]: item for item in developer_summary.get("items", [])}
    if by_name["native_package_upgrade_evidence_gate"]["status"] != "unavailable":
        raise AssertionError("developer mode did not record Docker-backed native upgrade as unavailable")
    if by_name["prepared_incus_snapshot_recipe"]["status"] != "unavailable":
        raise AssertionError("developer mode did not record Incus snapshot recipe as unavailable")

except BaseException as exc:
    print_failure_context(exc)
    raise SystemExit(1)

print("linux_package_activation_gate_self_test passed")
print(f"evidence: {self_test_dir}")
PY
  exit
fi

run_id="${AH_LINUX_PACKAGE_ACTIVATION_GATE_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
EVIDENCE_DIR="${AH_LINUX_PACKAGE_ACTIVATION_GATE_EVIDENCE_DIR:-$REPO_ROOT/target/test-logs/linux-package-activation-gate/$run_id}"
HOST_LOG="$EVIDENCE_DIR/host.log"
SUMMARY_JSON="$EVIDENCE_DIR/gate-summary.json"
CAPABILITIES_JSON="$EVIDENCE_DIR/host-capabilities.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"
trap failure_report EXIT

python3 - "$REPO_ROOT" "$EVIDENCE_DIR" "$run_id" "$HOST_LOG" "$SUMMARY_JSON" "$CAPABILITIES_JSON" "$@" <<'PY'
import argparse
import datetime as dt
import json
import os
import re
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

repo_root = Path(sys.argv[1])
evidence_dir = Path(sys.argv[2])
run_id = sys.argv[3]
host_log = Path(sys.argv[4])
summary_path = Path(sys.argv[5])
capabilities_path = Path(sys.argv[6])
argv = sys.argv[7:]

SCHEMA = "agent-harbor.linux-package-activation-gate.v1"
PORTABLE_SCHEMA = "agent-harbor.portable-linux-evidence-gate.v1"
INCUS_MARKER_SCHEMA = "agent-harbor.prepared-incus-snapshot.marker.v1"
RUN_ID_RE = re.compile(r"(?P<stamp>\d{8}T\d{6}Z)(?:-.+)?$")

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
POST_TAKEOVER_ROLLBACK_TARGETS = [
    "test-native-linux-deb-post-takeover-rollback-upgrade",
    "test-native-linux-rpm-post-takeover-rollback-upgrade",
    "test-native-linux-apk-post-takeover-rollback-upgrade",
    "test-native-linux-pacman-post-takeover-rollback-upgrade",
    "test-native-linux-deb-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade",
    "test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade",
]
PORTABLE_PROOFS = [
    "portable_tarball_upgrade",
    "appimage_upgrade",
    "appimage_rollback",
    "appimage_post_takeover_rollback",
]
DOCKER_KINDS = ["deb", "rpm", "apk", "pacman"]
PREPARED_CAPABILITY_BACKENDS = [
    "docker",
    "incus",
    "qemu-vm",
    "macos-ssh-host",
    "windows-ssh-host",
    "windows-winrm-host",
]
PREPARED_CAPABILITY_ASSERTIONS = [
    "host_capabilities_probed",
    "unique_evidence_dir",
    "unavailable_backends_recorded_with_reasons",
    "inventory_covers_required_backends",
    "base_artifact_schemes_validated",
    "selectors_are_exact_match",
    "quarantined_records_excluded",
    "duplicate_mutable_records_with_same_labels_have_distinct_ids",
    "malformed_records_fail_closed",
    "duplicate_mutable_resources_are_rejected",
    "runnable_claims_have_host_evidence",
    "runnable_claims_require_backend_capability",
    "does_not_run_restores_or_package_upgrades",
]
INCUS_LIFECYCLE_CHECKS = [
    "daemon_reachable",
    "local_prepared_image_selected",
    "base_launched",
    "snapshot_created",
    "restore_removed_mutation",
    "disposable_clone_started",
    "guest_validation_passed",
    "cleanup_deleted_clone_base",
    "lease_archived",
    "no_active_leases_remain",
]
INCUS_SNAPSHOT_CHECKS = [
    "daemon_reachable",
    "env_file_loaded",
    "local_cached_image_recorded",
    "prepare_record_valid",
    "base_instance_exists_before_validation",
    "snapshot_exists_before_validation",
    "base_metadata_valid",
    "snapshot_metadata_valid",
    "lease_metadata_matched",
    "disposable_clone_started",
    "clone_metadata_valid",
    "guest_commands_passed",
    "prepared_marker_valid",
    "clone_deleted_before_lease_release",
    "no_active_leases_remain",
    "base_cleanup_matched_requested_mode",
]
INCUS_METADATA_KEYS = [
    "user.agent-harbor.source-image-fingerprint",
    "user.agent-harbor.recipe-fingerprint",
    "user.agent-harbor.recipe-hash",
    "user.agent-harbor.generated-at",
    "user.agent-harbor.base-artifact-id",
    "user.agent-harbor.evidence-dir",
    "user.agent-harbor.prepared-marker-path",
    "user.agent-harbor.run-id",
]


@dataclass(frozen=True)
class ItemSpec:
    name: str
    summary_file: str
    arg_name: str
    env_name: str
    producer_name: str
    producer_command: list[str]
    capabilities: list[str]
    validator: str


ITEMS = [
    ItemSpec(
        "native_package_upgrade_evidence_gate",
        "evidence-gate-summary.json",
        "native_upgrade_evidence_dir",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_UPGRADE_DIR",
        "tests/native-linux-package-upgrade/run-linux-native-package-evidence-gate.sh",
        ["tests/native-linux-package-upgrade/run-linux-native-package-evidence-gate.sh"],
        ["linux", "docker"],
        "native_upgrade",
    ),
    ItemSpec(
        "native_package_rollback_evidence_gate",
        "rollback-evidence-gate-summary.json",
        "native_rollback_evidence_dir",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_ROLLBACK_DIR",
        "tests/native-linux-package-upgrade/run-linux-native-package-rollback-evidence-gate.sh",
        ["tests/native-linux-package-upgrade/run-linux-native-package-rollback-evidence-gate.sh"],
        ["linux", "docker"],
        "native_rollback",
    ),
    ItemSpec(
        "native_package_post_takeover_rollback_evidence_gate",
        "post-takeover-rollback-evidence-gate-summary.json",
        "native_post_takeover_rollback_evidence_dir",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_POST_TAKEOVER_ROLLBACK_DIR",
        "tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-evidence-gate.sh",
        ["tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-evidence-gate.sh"],
        ["linux", "docker"],
        "native_post_takeover_rollback",
    ),
    ItemSpec(
        "portable_appimage_evidence_gate",
        "portable-linux-evidence-gate-summary.json",
        "portable_evidence_dir",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_PORTABLE_DIR",
        "tests/portable-linux-upgrade/run-portable-linux-evidence-gate.sh",
        ["tests/portable-linux-upgrade/run-portable-linux-evidence-gate.sh"],
        ["linux", "docker"],
        "portable",
    ),
    ItemSpec(
        "prepared_guest_capability_contract",
        "prepared-guest-capabilities-summary.json",
        "prepared_capabilities_evidence_dir",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_PREPARED_CAPABILITIES_DIR",
        "tests/prepared-guest-capabilities/run-prepared-guest-capabilities-test.sh",
        ["tests/prepared-guest-capabilities/run-prepared-guest-capabilities-test.sh"],
        ["linux", "python3"],
        "prepared_capabilities",
    ),
    ItemSpec(
        "prepared_docker_guest_lifecycle",
        "assertions.json",
        "prepared_docker_evidence_dir",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_PREPARED_DOCKER_DIR",
        "tests/prepared-docker-guests/run-prepared-docker-guest-lifecycle-test.sh",
        ["tests/prepared-docker-guests/run-prepared-docker-guest-lifecycle-test.sh"],
        ["linux", "docker"],
        "prepared_docker",
    ),
    ItemSpec(
        "prepared_incus_guest_lifecycle",
        "assertions.json",
        "prepared_incus_lifecycle_evidence_dir",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_PREPARED_INCUS_LIFECYCLE_DIR",
        "tests/prepared-incus-guests/run-prepared-incus-guest-lifecycle-test.sh",
        ["tests/prepared-incus-guests/run-prepared-incus-guest-lifecycle-test.sh"],
        ["linux", "incus"],
        "prepared_incus_lifecycle",
    ),
    ItemSpec(
        "prepared_incus_snapshot_recipe",
        "prepare-record.json",
        "prepared_incus_snapshot_evidence_dir",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_PREPARED_INCUS_SNAPSHOT_DIR",
        "tests/prepared-incus-guests/prepare-prepared-incus-snapshot.sh --validate",
        ["tests/prepared-incus-guests/prepare-prepared-incus-snapshot.sh", "--validate"],
        ["linux", "incus"],
        "prepared_incus_snapshot",
    ),
]


class EvidenceError(Exception):
    def __init__(self, status: str, message: str) -> None:
        super().__init__(message)
        self.status = status


def now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def log(message: str) -> None:
    with host_log.open("a", encoding="utf-8") as f:
        f.write(f"{now()} {message}\n")


def load_json(path: Path) -> Any:
    try:
        with path.open("r", encoding="utf-8") as f:
            return json.load(f)
    except FileNotFoundError as exc:
        raise EvidenceError("missing", f"missing JSON file: {path}") from exc
    except json.JSONDecodeError as exc:
        raise EvidenceError("malformed", f"malformed JSON in {path}: {exc}") from exc


def require_object(value: Any, label: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise EvidenceError("malformed", f"{label} must be a JSON object")
    return value


def add_check(checks: list[dict[str, Any]], failures: list[str], name: str, passed: bool, detail: Any = None) -> None:
    checks.append({"name": name, "status": "passed" if passed else "failed", "detail": detail})
    if not passed:
        failures.append(f"{name} failed: {detail!r}")


def parse_timestamp(value: str) -> dt.datetime | None:
    match = RUN_ID_RE.match(value)
    if match:
        return dt.datetime.strptime(match.group("stamp"), "%Y%m%dT%H%M%SZ").replace(tzinfo=dt.timezone.utc)
    try:
        parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.astimezone(dt.timezone.utc)


def freshness(payloads: list[dict[str, Any]], evidence_path: Path, max_age_hours: float) -> dict[str, Any]:
    candidates: list[str] = []
    for payload in payloads:
        for key in ["run_id", "generated_at"]:
            value = payload.get(key)
            if isinstance(value, str) and value:
                candidates.append(value)
    candidates.append(evidence_path.name)

    parsed: dt.datetime | None = None
    parsed_from = ""
    for candidate in candidates:
        parsed = parse_timestamp(candidate)
        if parsed is not None:
            parsed_from = candidate
            break

    if parsed is None:
        return {
            "status": "failed",
            "failure": f"could not parse evidence timestamp from {candidates}",
            "parsed_from": None,
        }

    current = dt.datetime.now(dt.timezone.utc)
    age_hours = (current - parsed).total_seconds() / 3600.0
    if age_hours < -1.0:
        return {
            "status": "failed",
            "failure": f"evidence timestamp is in the future: {parsed.isoformat()}",
            "parsed_from": parsed_from,
            "timestamp": parsed.isoformat().replace("+00:00", "Z"),
            "age_hours": age_hours,
            "max_age_hours": max_age_hours,
        }
    if age_hours > max_age_hours:
        return {
            "status": "failed",
            "failure": f"evidence is stale: age_hours={age_hours:.2f} max_age_hours={max_age_hours:.2f}",
            "parsed_from": parsed_from,
            "timestamp": parsed.isoformat().replace("+00:00", "Z"),
            "age_hours": age_hours,
            "max_age_hours": max_age_hours,
        }
    return {
        "status": "passed",
        "parsed_from": parsed_from,
        "timestamp": parsed.isoformat().replace("+00:00", "Z"),
        "age_hours": age_hours,
        "max_age_hours": max_age_hours,
    }


def check_summary_status(payload: dict[str, Any], failures: list[str], checks: list[dict[str, Any]], expected: str = "passed") -> None:
    status = payload.get("status")
    add_check(checks, failures, f"summary_status_is_{expected}", status == expected, status)
    if status == "unavailable":
        failures.append("summary is marked unavailable")


def check_native_gate(evidence_path: Path, *, rollback: bool) -> tuple[list[dict[str, Any]], list[str], list[dict[str, Any]], dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    failures: list[str] = []
    summary_name = "rollback-evidence-gate-summary.json" if rollback else "evidence-gate-summary.json"
    payload = require_object(load_json(evidence_path / summary_name), summary_name)
    expected_targets = ROLLBACK_TARGETS if rollback else UPGRADE_TARGETS
    check_summary_status(payload, failures, checks)
    gate_failures = payload.get("gate_failures")
    add_check(checks, failures, "gate_failures_empty", gate_failures == [], gate_failures)
    proofs = payload.get("proofs")
    add_check(checks, failures, "proofs_is_list", isinstance(proofs, list), type(proofs).__name__)
    if not isinstance(proofs, list):
        proofs = []
    targets = [proof.get("target") for proof in proofs if isinstance(proof, dict)]
    add_check(checks, failures, "expected_target_set", sorted(targets) == sorted(expected_targets), targets)
    add_check(checks, failures, "expected_proof_count", len(proofs) == len(expected_targets), len(proofs))
    for target in expected_targets:
        proof = next((item for item in proofs if isinstance(item, dict) and item.get("target") == target), None)
        add_check(checks, failures, f"{target}_proof_present", proof is not None, target)
        if not isinstance(proof, dict):
            continue
        add_check(checks, failures, f"{target}_status_passed", proof.get("status") == "passed", proof.get("status"))
        proof_dir = Path(str(proof.get("evidence_dir") or ""))
        add_check(checks, failures, f"{target}_evidence_dir_exists", proof_dir.is_dir(), str(proof_dir))
    return checks, failures, [payload], {"summary_path": str(evidence_path / summary_name), "proof_count": len(proofs)}


def check_post_takeover_rollback_gate(evidence_path: Path) -> tuple[list[dict[str, Any]], list[str], list[dict[str, Any]], dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    failures: list[str] = []
    summary_name = "post-takeover-rollback-evidence-gate-summary.json"
    payload = require_object(load_json(evidence_path / summary_name), summary_name)
    check_summary_status(payload, failures, checks)
    gate_failures = payload.get("gate_failures")
    add_check(checks, failures, "gate_failures_empty", gate_failures == [], gate_failures)
    add_check(
        checks,
        failures,
        "summary_file_matches_post_takeover_producer",
        (evidence_path / summary_name).name == summary_name,
        str(evidence_path / summary_name),
    )
    matrix_summary = str(payload.get("matrix_summary") or "")
    add_check(
        checks,
        failures,
        "matrix_summary_matches_post_takeover_producer",
        matrix_summary.endswith("post-takeover-rollback-matrix-summary.json"),
        matrix_summary,
    )
    proofs = payload.get("proofs")
    add_check(checks, failures, "proofs_is_list", isinstance(proofs, list), type(proofs).__name__)
    if not isinstance(proofs, list):
        proofs = []
    targets = [proof.get("target") for proof in proofs if isinstance(proof, dict)]
    add_check(checks, failures, "expected_target_set", sorted(targets) == sorted(POST_TAKEOVER_ROLLBACK_TARGETS), targets)
    add_check(checks, failures, "expected_proof_count", len(proofs) == len(POST_TAKEOVER_ROLLBACK_TARGETS), len(proofs))
    for target in POST_TAKEOVER_ROLLBACK_TARGETS:
        proof = next((item for item in proofs if isinstance(item, dict) and item.get("target") == target), None)
        add_check(checks, failures, f"{target}_proof_present", proof is not None, target)
        if not isinstance(proof, dict):
            continue
        add_check(checks, failures, f"{target}_status_passed", proof.get("status") == "passed", proof.get("status"))
        proof_dir = Path(str(proof.get("evidence_dir") or ""))
        add_check(checks, failures, f"{target}_evidence_dir_exists", proof_dir.is_dir(), str(proof_dir))
    return checks, failures, [payload], {"summary_path": str(evidence_path / summary_name), "proof_count": len(proofs)}


def check_portable_gate(evidence_path: Path) -> tuple[list[dict[str, Any]], list[str], list[dict[str, Any]], dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    failures: list[str] = []
    payload = require_object(load_json(evidence_path / "portable-linux-evidence-gate-summary.json"), "portable-linux-evidence-gate-summary.json")
    check_summary_status(payload, failures, checks)
    add_check(checks, failures, "schema_matches", payload.get("schema") == PORTABLE_SCHEMA, payload.get("schema"))
    proofs = payload.get("proofs")
    add_check(checks, failures, "proofs_is_list", isinstance(proofs, list), type(proofs).__name__)
    if not isinstance(proofs, list):
        proofs = []
    names = [proof.get("name") for proof in proofs if isinstance(proof, dict)]
    add_check(checks, failures, "expected_proof_names", sorted(names) == sorted(PORTABLE_PROOFS), names)
    add_check(checks, failures, "expected_proof_count", len(proofs) == len(PORTABLE_PROOFS), len(proofs))
    for name in PORTABLE_PROOFS:
        proof = next((item for item in proofs if isinstance(item, dict) and item.get("name") == name), None)
        add_check(checks, failures, f"{name}_proof_present", proof is not None, name)
        if isinstance(proof, dict):
            add_check(checks, failures, f"{name}_status_passed", proof.get("status") == "passed", proof.get("status"))
    return checks, failures, [payload], {"summary_path": str(evidence_path / "portable-linux-evidence-gate-summary.json"), "schema": payload.get("schema")}


def check_prepared_capabilities(evidence_path: Path) -> tuple[list[dict[str, Any]], list[str], list[dict[str, Any]], dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    failures: list[str] = []
    payload = require_object(load_json(evidence_path / "prepared-guest-capabilities-summary.json"), "prepared-guest-capabilities-summary.json")
    check_summary_status(payload, failures, checks)
    add_check(
        checks,
        failures,
        "test_name_matches",
        payload.get("test_name") == "prepared_guest_capability_inventory_contract_detects_backends_and_validates_pool",
        payload.get("test_name"),
    )
    assertions = payload.get("assertions")
    add_check(checks, failures, "assertions_is_object", isinstance(assertions, dict), type(assertions).__name__)
    if not isinstance(assertions, dict):
        assertions = {}
    for key in PREPARED_CAPABILITY_ASSERTIONS:
        add_check(checks, failures, f"assertion_{key}", assertions.get(key) is True, assertions.get(key))
    capability_summary = payload.get("capability_summary")
    add_check(checks, failures, "capability_summary_is_object", isinstance(capability_summary, dict), type(capability_summary).__name__)
    if not isinstance(capability_summary, dict):
        capability_summary = {}
    for backend in PREPARED_CAPABILITY_BACKENDS:
        status = capability_summary.get(backend)
        add_check(checks, failures, f"{backend}_capability_record_present", isinstance(status, dict), status)
        if not isinstance(status, dict):
            continue
        available = status.get("available") is True
        reasons = status.get("reasons")
        refs = status.get("evidence_refs")
        add_check(checks, failures, f"{backend}_availability_is_bool", isinstance(status.get("available"), bool), status.get("available"))
        add_check(checks, failures, f"{backend}_evidence_refs_is_list", isinstance(refs, list), refs)
        if not available:
            add_check(checks, failures, f"{backend}_unavailable_has_reasons", isinstance(reasons, list) and bool(reasons), reasons)
    negative_fixtures = payload.get("negative_fixtures")
    add_check(checks, failures, "negative_fixtures_is_list", isinstance(negative_fixtures, list), type(negative_fixtures).__name__)
    if isinstance(negative_fixtures, list):
        for index, fixture in enumerate(negative_fixtures):
            add_check(checks, failures, f"negative_fixture_{index}_passed", isinstance(fixture, dict) and fixture.get("status") == "passed", fixture)
    add_check(checks, failures, "failures_empty", payload.get("failures") == [], payload.get("failures"))
    return checks, failures, [payload], {"summary_path": str(evidence_path / "prepared-guest-capabilities-summary.json")}


def check_prepared_docker(evidence_path: Path) -> tuple[list[dict[str, Any]], list[str], list[dict[str, Any]], dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    failures: list[str] = []
    payload = require_object(load_json(evidence_path / "assertions.json"), "assertions.json")
    check_summary_status(payload, failures, checks)
    add_check(checks, failures, "failures_empty", payload.get("failures") == [], payload.get("failures"))
    add_check(checks, failures, "active_leases_empty", payload.get("active_leases") == [], payload.get("active_leases"))
    add_check(checks, failures, "quarantine_records_empty", payload.get("quarantine_records") == [], payload.get("quarantine_records"))
    add_check(checks, failures, "archive_count_four", payload.get("archive_count") == 4, payload.get("archive_count"))
    results = payload.get("results")
    add_check(checks, failures, "results_is_list", isinstance(results, list), type(results).__name__)
    if not isinstance(results, list):
        results = []
    kinds = [result.get("kind") for result in results if isinstance(result, dict)]
    add_check(checks, failures, "expected_package_kinds", sorted(kinds) == sorted(DOCKER_KINDS), kinds)
    for kind in DOCKER_KINDS:
        result = next((item for item in results if isinstance(item, dict) and item.get("kind") == kind), None)
        add_check(checks, failures, f"{kind}_result_present", result is not None, kind)
        if not isinstance(result, dict):
            continue
        add_check(checks, failures, f"{kind}_lease_status_zero", result.get("lease_status") == 0, result.get("lease_status"))
        add_check(checks, failures, f"{kind}_checks_passed", result.get("checks_passed") is True, result.get("checks_passed"))
        add_check(checks, failures, f"{kind}_container_removed", result.get("container_removed") is True, result.get("container_removed"))
        add_check(checks, failures, f"{kind}_base_artifact_id_docker", str(result.get("base_artifact_id") or "").startswith("docker-image:"), result.get("base_artifact_id"))
        add_check(checks, failures, f"{kind}_image_tag_present", bool(result.get("image_tag")), result.get("image_tag"))
        add_check(checks, failures, f"{kind}_fingerprint_present", bool(result.get("fingerprint")), result.get("fingerprint"))
    return checks, failures, [payload], {"summary_path": str(evidence_path / "assertions.json")}


def check_prepared_incus_lifecycle(evidence_path: Path) -> tuple[list[dict[str, Any]], list[str], list[dict[str, Any]], dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    failures: list[str] = []
    payload = require_object(load_json(evidence_path / "assertions.json"), "assertions.json")
    check_summary_status(payload, failures, checks)
    add_check(checks, failures, "failures_empty", payload.get("failures") == [], payload.get("failures"))
    add_check(checks, failures, "active_leases_empty", payload.get("active_leases") == [], payload.get("active_leases"))
    add_check(checks, failures, "cleanup_before_release", payload.get("cleanup_completed_before_lease_release") is True, payload.get("cleanup_completed_before_lease_release"))
    add_check(checks, failures, "base_instance_generated", str(payload.get("base_instance") or "").startswith("ah-prepared-incus-base-"), payload.get("base_instance"))
    add_check(checks, failures, "clone_instance_generated", str(payload.get("clone_instance") or "").startswith("ah-prepared-incus-clone-"), payload.get("clone_instance"))
    check_map = payload.get("checks")
    add_check(checks, failures, "checks_is_object", isinstance(check_map, dict), type(check_map).__name__)
    if not isinstance(check_map, dict):
        check_map = payload
    for key in INCUS_LIFECYCLE_CHECKS:
        add_check(checks, failures, f"check_{key}", check_map.get(key) is True or payload.get(key) is True, check_map.get(key, payload.get(key)))
    return checks, failures, [payload], {"summary_path": str(evidence_path / "assertions.json")}


def check_prepared_incus_snapshot(evidence_path: Path) -> tuple[list[dict[str, Any]], list[str], list[dict[str, Any]], dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    failures: list[str] = []
    prepare = require_object(load_json(evidence_path / "prepare-record.json"), "prepare-record.json")
    validation_summary = require_object(load_json(evidence_path / "validation" / "validation-summary.json"), "validation/validation-summary.json")
    assertions = require_object(load_json(evidence_path / "validation" / "assertions.json"), "validation/assertions.json")
    marker = require_object(load_json(evidence_path / "prepare" / "prepared-marker.json"), "prepare/prepared-marker.json")
    check_summary_status(prepare, failures, checks, expected="prepared")
    check_summary_status(validation_summary, failures, checks)
    check_summary_status(assertions, failures, checks)
    add_check(checks, failures, "marker_schema_matches", marker.get("schema") == INCUS_MARKER_SCHEMA, marker.get("schema"))
    add_check(checks, failures, "validation_requested", prepare.get("validation_requested") is True, prepare.get("validation_requested"))
    add_check(checks, failures, "keep_not_requested", prepare.get("keep_requested") is False, prepare.get("keep_requested"))
    add_check(checks, failures, "base_artifact_id_incus_snapshot", str(prepare.get("base_artifact_id") or "").startswith("incus-snapshot:"), prepare.get("base_artifact_id"))
    add_check(checks, failures, "resource_id_incus_instance", str(prepare.get("resource_id") or "").startswith("incus-instance:"), prepare.get("resource_id"))
    metadata_keys = prepare.get("metadata_keys")
    add_check(checks, failures, "metadata_keys_is_list", isinstance(metadata_keys, list), metadata_keys)
    if not isinstance(metadata_keys, list):
        metadata_keys = []
    for key in INCUS_METADATA_KEYS:
        add_check(checks, failures, f"metadata_key_{key}", key in metadata_keys, metadata_keys)
    add_check(checks, failures, "validation_failures_empty", validation_summary.get("failures") == [], validation_summary.get("failures"))
    add_check(checks, failures, "assertion_failures_empty", assertions.get("failures") == [], assertions.get("failures"))
    add_check(checks, failures, "validation_active_leases_empty", validation_summary.get("active_leases") == [], validation_summary.get("active_leases"))
    add_check(checks, failures, "assertions_active_leases_empty", assertions.get("active_leases") == [], assertions.get("active_leases"))
    add_check(checks, failures, "validation_keep_base_false", validation_summary.get("keep_base") is False, validation_summary.get("keep_base"))
    check_map = assertions.get("checks")
    add_check(checks, failures, "checks_is_object", isinstance(check_map, dict), type(check_map).__name__)
    if not isinstance(check_map, dict):
        check_map = assertions
    for key in INCUS_SNAPSHOT_CHECKS:
        add_check(checks, failures, f"check_{key}", check_map.get(key) is True or assertions.get(key) is True, check_map.get(key, assertions.get(key)))
    return (
        checks,
        failures,
        [prepare, validation_summary, assertions],
        {
            "summary_path": str(evidence_path / "prepare-record.json"),
            "validation_summary": str(evidence_path / "validation" / "validation-summary.json"),
            "assertions": str(evidence_path / "validation" / "assertions.json"),
            "marker_schema": marker.get("schema"),
        },
    )


def validate_item_evidence(item: ItemSpec, evidence_path: Path, max_age_hours: float) -> dict[str, Any]:
    validators = {
        "native_upgrade": lambda path: check_native_gate(path, rollback=False),
        "native_rollback": lambda path: check_native_gate(path, rollback=True),
        "native_post_takeover_rollback": check_post_takeover_rollback_gate,
        "portable": check_portable_gate,
        "prepared_capabilities": check_prepared_capabilities,
        "prepared_docker": check_prepared_docker,
        "prepared_incus_lifecycle": check_prepared_incus_lifecycle,
        "prepared_incus_snapshot": check_prepared_incus_snapshot,
    }
    if not evidence_path.is_dir():
        return {
            "name": item.name,
            "status": "missing",
            "evidence_dir": str(evidence_path),
            "producer": item.producer_name,
            "failures": [f"evidence directory does not exist: {evidence_path}"],
            "checks": [],
        }
    try:
        checks, failures, payloads, extra = validators[item.validator](evidence_path)
    except EvidenceError as exc:
        return {
            "name": item.name,
            "status": exc.status,
            "evidence_dir": str(evidence_path),
            "producer": item.producer_name,
            "failures": [str(exc)],
            "checks": [],
        }
    except OSError as exc:
        return {
            "name": item.name,
            "status": "malformed",
            "evidence_dir": str(evidence_path),
            "producer": item.producer_name,
            "failures": [str(exc)],
            "checks": [],
        }

    freshness_result = freshness(payloads, evidence_path, max_age_hours)
    if freshness_result.get("status") != "passed":
        failures.append(str(freshness_result.get("failure")))
        checks.append({"name": "freshness", "status": "failed", "detail": freshness_result})
    else:
        checks.append({"name": "freshness", "status": "passed", "detail": freshness_result})

    status = "passed" if not failures else "failed"
    if freshness_result.get("status") != "passed":
        status = "stale"
    if any("summary is marked unavailable" in failure for failure in failures):
        status = "unavailable"

    return {
        "name": item.name,
        "status": status,
        "evidence_dir": str(evidence_path),
        "producer": item.producer_name,
        "required_capabilities": item.capabilities,
        "failures": failures,
        "checks": checks,
        **extra,
    }


def probe_command(probe_dir: Path, key: str, command: list[str], timeout: int = 8) -> dict[str, Any]:
    stdout_path = probe_dir / f"{key}.stdout.log"
    stderr_path = probe_dir / f"{key}.stderr.log"
    executable = shutil.which(command[0])
    record: dict[str, Any] = {
        "key": key,
        "command": command,
        "path": executable,
        "present": executable is not None,
        "stdout_log": str(stdout_path.relative_to(evidence_dir)),
        "stderr_log": str(stderr_path.relative_to(evidence_dir)),
    }
    if executable is None:
        stdout_path.write_text("", encoding="utf-8")
        stderr_path.write_text(f"{command[0]} not found in PATH\n", encoding="utf-8")
        record.update({"success": False, "status": None, "timed_out": False, "reason": f"{command[0]} command not found"})
        return record
    try:
        output = subprocess.run(command, capture_output=True, check=False, text=True, timeout=timeout)
    except subprocess.TimeoutExpired as exc:
        stdout_path.write_text(exc.stdout or "", encoding="utf-8")
        stderr_path.write_text((exc.stderr or "") + f"\ncommand timed out after {timeout}s\n", encoding="utf-8")
        record.update({"success": False, "status": None, "timed_out": True, "reason": f"{key} timed out after {timeout}s"})
        return record
    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    record.update({"success": output.returncode == 0, "status": output.returncode, "timed_out": False})
    if output.returncode != 0:
        record["reason"] = f"{key} exited with status {output.returncode}"
    return record


def capability_from_attempts(name: str, attempts: list[dict[str, Any]]) -> dict[str, Any]:
    available = any(attempt.get("success") for attempt in attempts)
    reasons = [str(attempt.get("reason") or f"{attempt.get('key')} failed") for attempt in attempts if not attempt.get("success")]
    return {
        "available": available,
        "reasons": [] if available else reasons,
        "evidence_refs": [
            ref
            for attempt in attempts
            for ref in [attempt.get("stdout_log"), attempt.get("stderr_log")]
            if isinstance(ref, str) and ref
        ],
        "attempts": attempts,
        "source": "probe",
        "name": name,
    }


def probe_capabilities(fixture_path: str) -> dict[str, Any]:
    if fixture_path:
        payload = require_object(load_json(Path(fixture_path)), "host capability fixture")
        for key, record in payload.items():
            if isinstance(record, dict):
                record.setdefault("source", "fixture")
        capabilities_path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        return payload

    probe_dir = evidence_dir / "probes"
    probe_dir.mkdir(parents=True, exist_ok=True)
    capabilities: dict[str, Any] = {
        "linux": {
            "available": sys.platform.startswith("linux"),
            "reasons": [] if sys.platform.startswith("linux") else [f"platform is {sys.platform}"],
            "evidence_refs": [],
            "source": "probe",
        },
        "python3": {
            "available": True,
            "reasons": [],
            "evidence_refs": [],
            "source": "probe",
            "version": sys.version,
        },
    }
    docker_attempts = [
        probe_command(probe_dir, "docker-version", ["docker", "--version"]),
        probe_command(probe_dir, "docker-info", ["docker", "info"], timeout=12),
    ]
    capabilities["docker"] = capability_from_attempts("docker", docker_attempts)
    if not all(attempt.get("success") for attempt in docker_attempts):
        capabilities["docker"]["available"] = False
        capabilities["docker"]["reasons"] = [str(attempt.get("reason") or f"{attempt.get('key')} failed") for attempt in docker_attempts if not attempt.get("success")]

    incus_attempts = [
        probe_command(probe_dir, "incus-version", ["incus", "version"]),
        probe_command(probe_dir, "incus-project-list", ["incus", "project", "list", "--format=json"], timeout=12),
        probe_command(probe_dir, "incus-info-json", ["incus", "info", "--format", "json"], timeout=12),
        probe_command(probe_dir, "incus-info-plain", ["incus", "info"], timeout=12),
    ]
    incus_available = incus_attempts[0].get("success") is True and any(attempt.get("success") for attempt in incus_attempts[1:])
    capabilities["incus"] = {
        "available": incus_available,
        "reasons": [] if incus_available else [str(attempt.get("reason") or f"{attempt.get('key')} failed") for attempt in incus_attempts if not attempt.get("success")],
        "evidence_refs": [
            ref
            for attempt in incus_attempts
            for ref in [attempt.get("stdout_log"), attempt.get("stderr_log")]
            if isinstance(ref, str) and ref
        ],
        "attempts": incus_attempts,
        "source": "probe",
        "name": "incus",
    }
    capabilities_path.write_text(json.dumps(capabilities, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return capabilities


def unavailable_capabilities(item: ItemSpec, capabilities: dict[str, Any]) -> list[str]:
    missing = []
    for capability in item.capabilities:
        record = capabilities.get(capability)
        if not isinstance(record, dict) or record.get("available") is not True:
            missing.append(capability)
    return missing


def parse_evidence_line(log_path: Path) -> str:
    evidence = ""
    for line in log_path.read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith("evidence: "):
            evidence = line[len("evidence: ") :].strip()
    return evidence


def run_producer(item: ItemSpec) -> tuple[Path | None, dict[str, Any]]:
    producer_log = evidence_dir / f"{item.name}.producer.log"
    command = [str(repo_root / part) if index == 0 else part for index, part in enumerate(item.producer_command)]
    log(f"running producer for {item.name}: {' '.join(command)}")
    with producer_log.open("w", encoding="utf-8") as f:
        result = subprocess.run(command, cwd=repo_root, stdout=f, stderr=subprocess.STDOUT, check=False, text=True)
    parsed = parse_evidence_line(producer_log)
    meta = {
        "producer_log": str(producer_log),
        "producer_status": result.returncode,
        "parsed_evidence_dir": parsed or None,
    }
    if result.returncode != 0:
        meta["producer_failure"] = f"producer exited with {result.returncode}"
        return (Path(parsed) if parsed else None), meta
    if not parsed:
        meta["producer_failure"] = "producer did not print an evidence line"
        return None, meta
    return Path(parsed), meta


def argument_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Validate Linux package activation coverage evidence.")
    parser.add_argument("--mode", choices=["release", "developer"], default=os.environ.get("AH_LINUX_PACKAGE_ACTIVATION_GATE_MODE", "release"))
    parser.add_argument("--run-producers", action="store_true", help="Run missing lower-level producers explicitly before validation.")
    parser.add_argument("--max-age-hours", type=float, default=float(os.environ.get("AH_LINUX_PACKAGE_ACTIVATION_GATE_MAX_AGE_HOURS", "72")))
    parser.add_argument("--host-capability-fixture", default=os.environ.get("AH_LINUX_PACKAGE_ACTIVATION_GATE_HOST_CAPABILITY_FIXTURE", ""))
    for item in ITEMS:
        parser.add_argument("--" + item.arg_name.replace("_", "-"), dest=item.arg_name, default=os.environ.get(item.env_name, ""))
    return parser


def main() -> int:
    args = argument_parser().parse_args(argv)
    log(f"repo_root={repo_root}")
    log(f"evidence_dir={evidence_dir}")
    log(f"mode={args.mode} run_producers={args.run_producers}")

    capabilities = probe_capabilities(args.host_capability_fixture)
    results: list[dict[str, Any]] = []

    for item in ITEMS:
        supplied = getattr(args, item.arg_name)
        item_evidence_path = Path(supplied).resolve() if supplied else None
        producer_meta: dict[str, Any] = {}
        missing_capabilities = unavailable_capabilities(item, capabilities)

        if item_evidence_path is None and args.run_producers:
            if args.mode == "developer" and missing_capabilities:
                results.append(
                    {
                        "name": item.name,
                        "status": "unavailable",
                        "producer": item.producer_name,
                        "required_capabilities": item.capabilities,
                        "unavailable_capabilities": missing_capabilities,
                        "evidence_dir": None,
                        "failures": [],
                        "checks": [],
                    }
                )
                continue
            item_evidence_path, producer_meta = run_producer(item)
            if producer_meta.get("producer_failure"):
                results.append(
                    {
                        "name": item.name,
                        "status": "failed",
                        "producer": item.producer_name,
                        "required_capabilities": item.capabilities,
                        "evidence_dir": str(item_evidence_path) if item_evidence_path else None,
                        "failures": [str(producer_meta["producer_failure"])],
                        "checks": [],
                        **producer_meta,
                    }
                )
                continue

        if item_evidence_path is None:
            if args.mode == "developer" and missing_capabilities:
                results.append(
                    {
                        "name": item.name,
                        "status": "unavailable",
                        "producer": item.producer_name,
                        "required_capabilities": item.capabilities,
                        "unavailable_capabilities": missing_capabilities,
                        "evidence_dir": None,
                        "failures": [],
                        "checks": [],
                    }
                )
            elif args.mode == "developer":
                results.append(
                    {
                        "name": item.name,
                        "status": "not_run",
                        "producer": item.producer_name,
                        "required_capabilities": item.capabilities,
                        "evidence_dir": None,
                        "failures": [],
                        "checks": [],
                    }
                )
            else:
                results.append(
                    {
                        "name": item.name,
                        "status": "missing",
                        "producer": item.producer_name,
                        "required_capabilities": item.capabilities,
                        "evidence_dir": None,
                        "failures": [
                            f"release mode requires {item.summary_file}; supply --{item.arg_name.replace('_', '-')} or pass --run-producers"
                        ],
                        "checks": [],
                    }
                )
            continue

        result = validate_item_evidence(item, item_evidence_path, args.max_age_hours)
        result["required_capabilities"] = item.capabilities
        result["unavailable_capabilities"] = missing_capabilities
        result.update(producer_meta)
        results.append(result)

    release_failures = [
        f"{item['name']}: {item['status']}: {failure}"
        for item in results
        if item.get("status") != "passed"
        for failure in (item.get("failures") or [item.get("status")])
    ]
    developer_failures = [
        f"{item['name']}: {item['status']}: {failure}"
        for item in results
        if item.get("status") in {"failed", "malformed", "stale"}
        for failure in (item.get("failures") or [item.get("status")])
    ]

    if args.mode == "release":
        overall_status = "passed" if not release_failures else "failed"
        release_coverage = overall_status == "passed"
        failures = release_failures
    else:
        overall_status = "passed" if not developer_failures else "failed"
        release_coverage = False
        failures = developer_failures

    summary = {
        "schema": SCHEMA,
        "run_id": run_id,
        "generated_at": now(),
        "mode": args.mode,
        "status": overall_status,
        "release_coverage": release_coverage,
        "run_producers": args.run_producers,
        "max_age_hours": args.max_age_hours,
        "gate_evidence_dir": str(evidence_dir),
        "host_capabilities_path": str(capabilities_path),
        "host_capabilities": capabilities,
        "items": results,
        "failures": failures,
        "limits": [
            "Linux completed package-activation slices only",
            "developer mode is not release coverage",
            "does not claim Incus package-manager workloads",
            "does not claim VM, macOS, or Windows package workloads",
            "does not claim AppImage auto-update",
            "does not claim full M6 or M7 completion",
        ],
    }
    summary_path.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    if overall_status != "passed":
        print(f"linux package activation gate failed; summary: {summary_path}", file=sys.stderr)
        for failure in failures[:20]:
            print(f"failure: {failure}", file=sys.stderr)
        return 1
    return 0


raise SystemExit(main())
PY

trap - EXIT
printf 'linux_package_activation_gate passed\n'
printf 'evidence: %s\n' "$EVIDENCE_DIR"
