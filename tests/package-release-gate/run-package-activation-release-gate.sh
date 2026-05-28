#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
SCRIPT_PATH="$SCRIPT_DIR/run-package-activation-release-gate.sh"

run_id="${AH_PACKAGE_ACTIVATION_RELEASE_GATE_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
EVIDENCE_DIR="${AH_PACKAGE_ACTIVATION_RELEASE_GATE_EVIDENCE_DIR:-$REPO_ROOT/target/test-logs/package-activation-release-gate/$run_id}"
HOST_LOG="$EVIDENCE_DIR/host.log"
SUMMARY_JSON="$EVIDENCE_DIR/gate-summary.json"
SELF_TEST_SUMMARY_JSON="$EVIDENCE_DIR/self-test-summary.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ] || [ "${AH_PACKAGE_ACTIVATION_RELEASE_GATE_SUPPRESS_FAILURE_REPORT:-}" = "1" ]; then
    return
  fi

  printf 'package_activation_release_gate failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  if [ -f "$HOST_LOG" ]; then
    printf 'host_log: %s (%s bytes)\n' "$HOST_LOG" "$(wc -c <"$HOST_LOG")" >&2
  fi
  if [ -f "$SUMMARY_JSON" ]; then
    printf 'summary: %s (%s bytes)\n' "$SUMMARY_JSON" "$(wc -c <"$SUMMARY_JSON")" >&2
  fi
  find "$EVIDENCE_DIR" -maxdepth 5 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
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

run_self_test() {
  python3 - "$SCRIPT_PATH" "$REPO_ROOT" "$EVIDENCE_DIR" "$SELF_TEST_SUMMARY_JSON" <<'PY'
import copy
import datetime as dt
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

script = Path(sys.argv[1])
repo_root = Path(sys.argv[2])
evidence_dir = Path(sys.argv[3])
self_test_summary = Path(sys.argv[4])
cases_dir = evidence_dir / "cases"
gate_runs_dir = evidence_dir / "gate-runs"
cases_dir.mkdir(parents=True, exist_ok=True)
gate_runs_dir.mkdir(parents=True, exist_ok=True)

REQUIRED = [
    ("nix-home-manager", "home-manager", "nix-home-manager-activation-gate", "vm"),
    ("nixos-system-package", "nixos", "nixos-system-activation-gate", "vm"),
    ("agent-harbor-nixpkgs-fork", "nixpkgs-fork", "nixpkgs-fork-activation-gate", "vm"),
    ("debian-native-linux", "deb", "debian-native-package-gate", "container"),
    ("rpm-native-linux", "rpm", "rpm-native-package-gate", "container"),
    ("apk-native-linux", "apk", "apk-native-package-gate", "container"),
    ("pacman-native-linux", "pacman", "pacman-native-package-gate", "container"),
    ("linux-portable-tarball-appimage", "portable-appimage", "linux-portable-appimage-gate", "container"),
    ("homebrew", "homebrew", "homebrew-activation-gate", "disposable-host"),
    ("macos-app-bundle-dmg-cask", "macos-dmg-cask", "macos-app-bundle-cask-gate", "disposable-host"),
    ("windows-nsis", "windows-nsis", "windows-nsis-activation-gate", "vm"),
    ("windows-msi", "windows-msi", "windows-msi-activation-gate", "vm"),
    ("docker-rolling-replacement", "docker-image", "docker-rolling-replacement-gate", "container"),
]


def now() -> str:
    return dt.datetime.now(dt.timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z")


def old() -> str:
    return (dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=14)).replace(microsecond=0).isoformat().replace("+00:00", "Z")


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def base_summary(family: str, channel: str, producer: str, environment_kind: str) -> dict[str, Any]:
    summary: dict[str, Any] = {
        "schema": "agent-harbor.package-activation-evidence.v1",
        "producer": producer,
        "family": family,
        "channel": channel,
        "status": "passed",
        "mode": "release",
        "release_coverage": True,
        "generated_at": now(),
        "environment": {"kind": environment_kind, "lifecycle": "disposable"},
        "coverage": {
            "activation": "passed",
            "upgrade": "passed",
            "rollback": "passed",
            "post_takeover_rollback": "passed",
            "cleanup": "passed",
        },
    }
    if family == "docker-rolling-replacement":
        summary["coverage"] = {"cleanup": "passed"}
        summary["boundary"] = {
            "type": "rolling-replacement",
            "status": "passed",
            "in_place_hot_upgrade": False,
            "documented_boundary": True,
            "new_container_healthy": True,
            "old_container_drained": True,
        }
    return summary


def write_bundle(root: Path, summaries: list[dict[str, Any]]) -> Path:
    if root.exists():
        shutil.rmtree(root)
    root.mkdir(parents=True, exist_ok=True)
    for item in summaries:
        write_json(root / str(item["family"]) / "package-activation-evidence.json", item)
    return root


def good_summaries() -> list[dict[str, Any]]:
    return [base_summary(*item) for item in REQUIRED]


def run_gate(label: str, bundle: Path, expect_success: bool) -> dict[str, Any]:
    gate_dir = gate_runs_dir / label
    env = os.environ.copy()
    env["AH_PACKAGE_ACTIVATION_RELEASE_GATE_EVIDENCE_DIR"] = str(gate_dir)
    env["AH_PACKAGE_ACTIVATION_RELEASE_GATE_SUPPRESS_FAILURE_REPORT"] = "1"
    output = subprocess.run(
        [str(script), "--evidence-dir", str(bundle)],
        cwd=repo_root,
        text=True,
        capture_output=True,
        check=False,
        env=env,
    )
    (evidence_dir / f"{label}.log").write_text(
        f"status={output.returncode}\nstdout=\n{output.stdout}\nstderr=\n{output.stderr}\n",
        encoding="utf-8",
    )
    if expect_success and output.returncode != 0:
        raise AssertionError(f"{label}: expected success, got {output.returncode}; log={evidence_dir / (label + '.log')}")
    if not expect_success and output.returncode == 0:
        raise AssertionError(f"{label}: expected failure, got success; log={evidence_dir / (label + '.log')}")
    summary_path = gate_dir / "gate-summary.json"
    if not summary_path.is_file():
        raise AssertionError(f"{label}: missing gate summary {summary_path}")
    summary = read_json(summary_path)
    if expect_success and summary.get("status") != "passed":
        raise AssertionError(f"{label}: success run did not report passed")
    if not expect_success and summary.get("status") != "failed":
        raise AssertionError(f"{label}: failure run did not report failed")
    return summary


results: list[dict[str, Any]] = []


def case(
    label: str,
    summaries: list[dict[str, Any]],
    expect_success: bool,
    expected_failure_terms: list[str] | None = None,
) -> None:
    bundle = write_bundle(cases_dir / label, summaries)
    summary = run_gate(label, bundle, expect_success)
    if expected_failure_terms:
        failures_text = "\n".join(str(item) for item in summary.get("failures", []))
        for term in expected_failure_terms:
            if term not in failures_text:
                raise AssertionError(f"{label}: expected failure term {term!r}; failures={failures_text}")
    results.append(
        {
            "case": label,
            "expected": "passed" if expect_success else "failed",
            "status": summary["status"],
            "failure_count": len(summary.get("failures", [])),
            "release_coverage": summary.get("release_coverage"),
        }
    )


case("release-complete", good_summaries(), True)

missing = [item for item in good_summaries() if item["family"] != "windows-msi"]
case("release-missing-family", missing, False)

linux_families = {
    "debian-native-linux",
    "rpm-native-linux",
    "apk-native-linux",
    "pacman-native-linux",
    "linux-portable-tarball-appimage",
    "docker-rolling-replacement",
}
case("release-linux-only", [item for item in good_summaries() if item["family"] in linux_families], False)

malformed_bundle = write_bundle(cases_dir / "release-malformed", good_summaries())
(malformed_bundle / "homebrew" / "package-activation-evidence.json").write_text("{not-json\n", encoding="utf-8")
summary = run_gate("release-malformed", malformed_bundle, False)
results.append({"case": "release-malformed", "expected": "failed", "status": summary["status"], "failure_count": len(summary.get("failures", []))})

failing = good_summaries()
failing[0]["status"] = "failed"
case("release-failing", failing, False)

stale = good_summaries()
stale[1]["generated_at"] = old()
case("release-stale", stale, False)

non_release = good_summaries()
non_release[2]["mode"] = "developer"
non_release[2]["release_coverage"] = False
case("release-non-release", non_release, False)

local_simulator = good_summaries()
local_simulator[3]["environment"] = {"kind": "local-simulator", "lifecycle": "fixture"}
case("release-local-simulator", local_simulator, False)

wrong_identity = good_summaries()
wrong_identity[8]["family"] = "debian-native-linux"
case("release-wrong-family", wrong_identity, False)

wrong_producer = good_summaries()
wrong_producer[9]["producer"] = "homebrew-activation-gate"
case("release-wrong-producer", wrong_producer, False)

missing_rollback = good_summaries()
del missing_rollback[3]["coverage"]["rollback"]
case("release-missing-rollback-coverage", missing_rollback, False, ["coverage.rollback must be passed"])

failing_rollback = good_summaries()
failing_rollback[4]["coverage"]["rollback"] = "failed"
case("release-failing-rollback-coverage", failing_rollback, False, ["coverage.rollback must be passed"])

missing_post_takeover_rollback = good_summaries()
del missing_post_takeover_rollback[5]["coverage"]["post_takeover_rollback"]
case(
    "release-missing-post-takeover-rollback-coverage",
    missing_post_takeover_rollback,
    False,
    ["coverage.post_takeover_rollback must be passed"],
)

failing_post_takeover_rollback = good_summaries()
failing_post_takeover_rollback[6]["coverage"]["post_takeover_rollback"] = "failed"
case(
    "release-failing-post-takeover-rollback-coverage",
    failing_post_takeover_rollback,
    False,
    ["coverage.post_takeover_rollback must be passed"],
)

docker_in_place = good_summaries()
docker = docker_in_place[-1]
docker["boundary"] = {
    "type": "in-place-hot-upgrade",
    "status": "passed",
    "in_place_hot_upgrade": True,
    "documented_boundary": False,
    "new_container_healthy": True,
    "old_container_drained": True,
}
case("release-docker-in-place", docker_in_place, False)

write_json(
    self_test_summary,
    {
        "status": "passed",
        "evidence_dir": str(evidence_dir),
        "cases": results,
        "fixture_policy": "fixtures only; does not satisfy the production release gate",
    },
)
PY
}

run_gate() {
  python3 - "$REPO_ROOT" "$EVIDENCE_DIR" "$SUMMARY_JSON" "$@" <<'PY'
import argparse
import datetime as dt
import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

repo_root = Path(sys.argv[1])
evidence_dir = Path(sys.argv[2])
summary_path = Path(sys.argv[3])
argv = sys.argv[4:]

GATE_SCHEMA = "agent-harbor.package-activation-release-gate.v1"
EVIDENCE_SCHEMA = "agent-harbor.package-activation-evidence.v1"
ALLOWED_ENVIRONMENTS = {"container", "vm", "disposable-host"}


@dataclass(frozen=True)
class RequiredFamily:
    family: str
    channel: str
    display: str
    producer: str
    docker_boundary: bool = False


REQUIRED = [
    RequiredFamily("nix-home-manager", "home-manager", "Nix Home Manager", "nix-home-manager-activation-gate"),
    RequiredFamily("nixos-system-package", "nixos", "NixOS system package", "nixos-system-activation-gate"),
    RequiredFamily("agent-harbor-nixpkgs-fork", "nixpkgs-fork", "agent-harbor/nixpkgs fork", "nixpkgs-fork-activation-gate"),
    RequiredFamily("debian-native-linux", "deb", "Debian native Linux", "debian-native-package-gate"),
    RequiredFamily("rpm-native-linux", "rpm", "RPM native Linux", "rpm-native-package-gate"),
    RequiredFamily("apk-native-linux", "apk", "APK native Linux", "apk-native-package-gate"),
    RequiredFamily("pacman-native-linux", "pacman", "Pacman native Linux", "pacman-native-package-gate"),
    RequiredFamily("linux-portable-tarball-appimage", "portable-appimage", "Linux portable tarball/AppImage", "linux-portable-appimage-gate"),
    RequiredFamily("homebrew", "homebrew", "Homebrew", "homebrew-activation-gate"),
    RequiredFamily("macos-app-bundle-dmg-cask", "macos-dmg-cask", "macOS app bundle/DMG or cask", "macos-app-bundle-cask-gate"),
    RequiredFamily("windows-nsis", "windows-nsis", "Windows NSIS", "windows-nsis-activation-gate"),
    RequiredFamily("windows-msi", "windows-msi", "Windows MSI", "windows-msi-activation-gate"),
    RequiredFamily("docker-rolling-replacement", "docker-image", "Docker rolling replacement", "docker-rolling-replacement-gate", True),
]
REQUIRED_BY_KEY = {(item.family, item.channel): item for item in REQUIRED}


def utc_now() -> dt.datetime:
    return dt.datetime.now(dt.timezone.utc)


def parse_timestamp(value: Any) -> dt.datetime | None:
    if not isinstance(value, str):
        return None
    candidate = value
    if candidate.endswith("Z"):
        candidate = candidate[:-1] + "+00:00"
    try:
        parsed = dt.datetime.fromisoformat(candidate)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        return None
    return parsed.astimezone(dt.timezone.utc)


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def discover_summaries(files: list[str], dirs: list[str]) -> tuple[list[Path], list[str]]:
    failures: list[str] = []
    paths: list[Path] = []
    for raw in files:
        path = Path(raw)
        if not path.is_file():
            failures.append(f"evidence summary is missing or not a file: {path}")
        else:
            paths.append(path)
    for raw in dirs:
        directory = Path(raw)
        if not directory.is_dir():
            failures.append(f"evidence directory is missing or not a directory: {directory}")
            continue
        found = sorted(directory.glob("**/package-activation-evidence.json"))
        if not found:
            failures.append(f"evidence directory contains no package-activation-evidence.json files: {directory}")
        paths.extend(found)
    return paths, failures


def load_summary(path: Path) -> tuple[dict[str, Any] | None, str | None]:
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:
        return None, f"{path}: malformed JSON: {exc}"
    if not isinstance(payload, dict):
        return None, f"{path}: JSON root must be an object"
    payload["_source_path"] = str(path)
    return payload, None


def validate_common(payload: dict[str, Any], required: RequiredFamily, now: dt.datetime, max_age: dt.timedelta) -> list[str]:
    failures: list[str] = []
    source = payload.get("_source_path", "<unknown>")
    if payload.get("schema") != EVIDENCE_SCHEMA:
        failures.append(f"{source}: schema must be {EVIDENCE_SCHEMA}")
    if payload.get("producer") != required.producer:
        failures.append(f"{source}: producer {payload.get('producer')!r} does not match {required.producer!r}")
    if payload.get("status") != "passed":
        failures.append(f"{source}: status must be passed")
    if payload.get("mode") != "release":
        failures.append(f"{source}: mode must be release")
    if payload.get("release_coverage") is not True:
        failures.append(f"{source}: release_coverage must be true")
    generated_at = parse_timestamp(payload.get("generated_at"))
    if generated_at is None:
        failures.append(f"{source}: generated_at must be an RFC3339 UTC timestamp")
    elif generated_at > now + dt.timedelta(minutes=5):
        failures.append(f"{source}: generated_at is in the future")
    elif now - generated_at > max_age:
        failures.append(f"{source}: evidence is stale")
    environment = payload.get("environment")
    kind = environment.get("kind") if isinstance(environment, dict) else None
    if kind not in ALLOWED_ENVIRONMENTS:
        failures.append(f"{source}: environment.kind must be container, vm, or disposable-host")
    return failures


def validate_standard_coverage(payload: dict[str, Any]) -> list[str]:
    source = payload.get("_source_path", "<unknown>")
    coverage = payload.get("coverage")
    if not isinstance(coverage, dict):
        return [f"{source}: coverage must be an object"]
    failures = []
    for key in ["activation", "upgrade", "rollback", "post_takeover_rollback", "cleanup"]:
        if coverage.get(key) != "passed":
            failures.append(f"{source}: coverage.{key} must be passed")
    return failures


def validate_docker_boundary(payload: dict[str, Any]) -> list[str]:
    source = payload.get("_source_path", "<unknown>")
    failures: list[str] = []
    coverage = payload.get("coverage")
    if not isinstance(coverage, dict) or coverage.get("cleanup") != "passed":
        failures.append(f"{source}: Docker coverage.cleanup must be passed")
    boundary = payload.get("boundary")
    if not isinstance(boundary, dict):
        return failures + [f"{source}: Docker boundary proof must be an object"]
    checks = {
        "type": "rolling-replacement",
        "status": "passed",
        "in_place_hot_upgrade": False,
        "documented_boundary": True,
        "new_container_healthy": True,
        "old_container_drained": True,
    }
    for key, expected in checks.items():
        if boundary.get(key) != expected:
            failures.append(f"{source}: boundary.{key} must be {expected!r}")
    return failures


def main() -> int:
    parser = argparse.ArgumentParser(description="Validate package activation release-gate evidence summaries.")
    parser.add_argument("--mode", choices=["release"], default="release")
    parser.add_argument("--evidence-summary", action="append", default=[])
    parser.add_argument("--evidence-dir", action="append", default=[])
    parser.add_argument("--max-age-hours", type=float, default=72.0)
    args = parser.parse_args(argv)

    now = utc_now()
    input_paths, failures = discover_summaries(args.evidence_summary, args.evidence_dir)
    loaded: list[dict[str, Any]] = []
    for path in input_paths:
        payload, error = load_summary(path)
        if error:
            failures.append(error)
        elif payload is not None:
            loaded.append(payload)

    by_key: dict[tuple[str, str], list[dict[str, Any]]] = {}
    for payload in loaded:
        key = (str(payload.get("family")), str(payload.get("channel")))
        by_key.setdefault(key, []).append(payload)

    for key, payloads in by_key.items():
        if key not in REQUIRED_BY_KEY:
            source_paths = ", ".join(str(item.get("_source_path")) for item in payloads)
            failures.append(f"unexpected package family/channel evidence {key[0]}/{key[1]} from {source_paths}")
        elif len(payloads) > 1:
            failures.append(f"duplicate evidence for package family/channel {key[0]}/{key[1]}")

    family_results: list[dict[str, Any]] = []
    max_age = dt.timedelta(hours=args.max_age_hours)
    for required in REQUIRED:
        key = (required.family, required.channel)
        payloads = by_key.get(key, [])
        item_failures: list[str] = []
        payload = payloads[0] if len(payloads) == 1 else None
        if payload is None:
            item_failures.append(f"missing evidence for {required.display} ({required.family}/{required.channel})")
        else:
            item_failures.extend(validate_common(payload, required, now, max_age))
            if required.docker_boundary:
                item_failures.extend(validate_docker_boundary(payload))
            else:
                item_failures.extend(validate_standard_coverage(payload))
        failures.extend(item_failures)
        family_results.append(
            {
                "family": required.family,
                "channel": required.channel,
                "display": required.display,
                "producer": required.producer,
                "status": "passed" if not item_failures else "failed",
                "evidence_summary": payload.get("_source_path") if payload else None,
                "failures": item_failures,
            }
        )

    status = "failed" if failures else "passed"
    summary = {
        "schema": GATE_SCHEMA,
        "status": status,
        "mode": args.mode,
        "release_coverage": status == "passed",
        "generated_at": now.replace(microsecond=0).isoformat().replace("+00:00", "Z"),
        "evidence_dir": str(evidence_dir),
        "required_family_count": len(REQUIRED),
        "input_summaries": [str(path) for path in input_paths],
        "families": family_results,
        "failures": failures,
        "limits": [
            "policy checker only",
            "does not produce activation evidence",
            "fixture self-tests do not satisfy the production release gate",
        ],
    }
    write_json(summary_path, summary)
    return 0 if status == "passed" else 1


raise SystemExit(main())
PY
}

main() {
  need python3
  log "package activation release gate evidence dir: $EVIDENCE_DIR"

  if [ "${1:-}" = "--self-test" ]; then
    shift
    if [ "$#" -ne 0 ]; then
      printf '--self-test does not accept additional arguments\n' >&2
      exit 2
    fi
    run_self_test
    trap - EXIT
    printf 'package_activation_release_gate_self_test passed\n'
    printf 'evidence: %s\n' "$EVIDENCE_DIR"
    printf 'summary: %s\n' "$SELF_TEST_SUMMARY_JSON"
    return
  fi

  run_gate "$@"
  trap - EXIT
  printf 'package_activation_release_gate passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
  printf 'summary: %s\n' "$SUMMARY_JSON"
}

main "$@"
