#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
APPIMAGE_SCRIPT_DIR="$REPO_ROOT/tests/appimage-linux-upgrade"

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/portable-linux-evidence-gate/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
PORTABLE_LOG="$EVIDENCE_DIR/portable-tarball-proof.log"
APPIMAGE_UPGRADE_LOG="$EVIDENCE_DIR/appimage-upgrade-proof.log"
APPIMAGE_ROLLBACK_LOG="$EVIDENCE_DIR/appimage-rollback-proof.log"
APPIMAGE_POST_TAKEOVER_ROLLBACK_LOG="$EVIDENCE_DIR/appimage-post-takeover-rollback-proof.log"
SUMMARY_JSON="$EVIDENCE_DIR/portable-linux-evidence-gate-summary.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

PORTABLE_DIR=${AH_PORTABLE_LINUX_EVIDENCE_GATE_TARBALL_DIR:-}
APPIMAGE_UPGRADE_DIR=${AH_PORTABLE_LINUX_EVIDENCE_GATE_APPIMAGE_UPGRADE_DIR:-}
APPIMAGE_ROLLBACK_DIR=${AH_PORTABLE_LINUX_EVIDENCE_GATE_APPIMAGE_ROLLBACK_DIR:-}
APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR=${AH_PORTABLE_LINUX_EVIDENCE_GATE_APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR:-}
PORTABLE_SOURCE=auto
APPIMAGE_UPGRADE_SOURCE=auto
APPIMAGE_ROLLBACK_SOURCE=auto
APPIMAGE_POST_TAKEOVER_ROLLBACK_SOURCE=auto
REUSED_APPIMAGE_PATH=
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

Without input directories, runs fresh Linux Docker-backed portable proofs:
  - portable tarball upgrade
  - AppImage upgrade
  - AppImage rollback upgrade
  - AppImage post-takeover rollback upgrade

The fresh path unsets AH_APPIMAGE_PATH for the AppImage upgrade proof so that it
builds a real AppImage with the repo-pinned Nix bundler. The rollback proofs then
reuse that real AppImage through AH_APPIMAGE_PATH.

Options:
  --portable-tarball-evidence-dir DIR                   Validate an existing portable tarball proof.
  --appimage-upgrade-evidence-dir DIR                   Validate an existing AppImage upgrade proof.
  --appimage-rollback-evidence-dir DIR                  Validate an existing AppImage rollback proof.
  --appimage-post-takeover-rollback-evidence-dir DIR    Validate an existing AppImage post-takeover rollback proof.
  -h, --help                                            Show this help text.

Environment equivalents:
  AH_PORTABLE_LINUX_EVIDENCE_GATE_TARBALL_DIR
  AH_PORTABLE_LINUX_EVIDENCE_GATE_APPIMAGE_UPGRADE_DIR
  AH_PORTABLE_LINUX_EVIDENCE_GATE_APPIMAGE_ROLLBACK_DIR
  AH_PORTABLE_LINUX_EVIDENCE_GATE_APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR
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
    --appimage-upgrade-evidence-dir)
      [ "$#" -ge 2 ] || {
        usage >&2
        exit 2
      }
      APPIMAGE_UPGRADE_DIR=$2
      APPIMAGE_UPGRADE_SOURCE=existing
      shift 2
      ;;
    --appimage-rollback-evidence-dir)
      [ "$#" -ge 2 ] || {
        usage >&2
        exit 2
      }
      APPIMAGE_ROLLBACK_DIR=$2
      APPIMAGE_ROLLBACK_SOURCE=existing
      shift 2
      ;;
    --appimage-post-takeover-rollback-evidence-dir)
      [ "$#" -ge 2 ] || {
        usage >&2
        exit 2
      }
      APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR=$2
      APPIMAGE_POST_TAKEOVER_ROLLBACK_SOURCE=existing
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
  if [ "$APPIMAGE_UPGRADE_SOURCE" = auto ] && [ -n "$APPIMAGE_UPGRADE_DIR" ]; then
    APPIMAGE_UPGRADE_SOURCE=existing
  fi
  if [ "$APPIMAGE_ROLLBACK_SOURCE" = auto ] && [ -n "$APPIMAGE_ROLLBACK_DIR" ]; then
    APPIMAGE_ROLLBACK_SOURCE=existing
  fi
  if [ "$APPIMAGE_POST_TAKEOVER_ROLLBACK_SOURCE" = auto ] && [ -n "$APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR" ]; then
    APPIMAGE_POST_TAKEOVER_ROLLBACK_SOURCE=existing
  fi
}

parse_line_value() {
  local prefix=$1
  local log_file=$2
  awk -v prefix="$prefix" 'index($0, prefix) == 1 { value = substr($0, length(prefix) + 1) } END { if (value != "") print value }' "$log_file"
}

parse_appimage_path() {
  local evidence_dir=$1
  local build_log="$evidence_dir/appimage-build.log"
  if [ ! -f "$build_log" ]; then
    return 1
  fi
  awk 'index($0, "appimage=") == 1 { value = substr($0, 10) } END { if (value != "") print value }' "$build_log"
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

run_appimage_upgrade_proof() {
  log "running fresh AppImage upgrade proof with AH_APPIMAGE_PATH unset"
  FAILED_LOG="$APPIMAGE_UPGRADE_LOG"
  env -u AH_APPIMAGE_PATH "$APPIMAGE_SCRIPT_DIR/run-appimage-upgrade-test.sh" >"$APPIMAGE_UPGRADE_LOG" 2>&1
  APPIMAGE_UPGRADE_DIR=$(parse_line_value "evidence: " "$APPIMAGE_UPGRADE_LOG")
  APPIMAGE_UPGRADE_SOURCE=fresh
  if [ -z "$APPIMAGE_UPGRADE_DIR" ]; then
    printf 'AppImage upgrade proof did not print an evidence line\n' >>"$APPIMAGE_UPGRADE_LOG"
    exit 1
  fi
  log "AppImage upgrade evidence dir: $APPIMAGE_UPGRADE_DIR"
}

run_appimage_rollback_proof() {
  log "running fresh AppImage rollback proof"
  FAILED_LOG="$APPIMAGE_ROLLBACK_LOG"
  REUSED_APPIMAGE_PATH=$(parse_appimage_path "$APPIMAGE_UPGRADE_DIR" || true)
  if [ -z "$REUSED_APPIMAGE_PATH" ] || [ ! -x "$REUSED_APPIMAGE_PATH" ]; then
    {
      printf 'AppImage upgrade proof did not produce an executable appimage= artifact for rollback reuse\n'
      printf 'upgrade_evidence=%s\n' "$APPIMAGE_UPGRADE_DIR"
      printf 'parsed_appimage=%s\n' "$REUSED_APPIMAGE_PATH"
    } >>"$APPIMAGE_ROLLBACK_LOG"
    exit 1
  fi
  log "reusing AppImage from upgrade proof: $REUSED_APPIMAGE_PATH"
  env AH_APPIMAGE_PATH="$REUSED_APPIMAGE_PATH" \
    "$APPIMAGE_SCRIPT_DIR/run-appimage-rollback-upgrade-test.sh" \
    >"$APPIMAGE_ROLLBACK_LOG" 2>&1

  APPIMAGE_ROLLBACK_DIR=$(parse_line_value "evidence: " "$APPIMAGE_ROLLBACK_LOG")
  APPIMAGE_ROLLBACK_SOURCE=fresh
  if [ -z "$APPIMAGE_ROLLBACK_DIR" ]; then
    printf 'AppImage rollback proof did not print an evidence line\n' >>"$APPIMAGE_ROLLBACK_LOG"
    exit 1
  fi
  log "AppImage rollback evidence dir: $APPIMAGE_ROLLBACK_DIR"
}

run_appimage_post_takeover_rollback_proof() {
  log "running fresh AppImage post-takeover rollback proof"
  FAILED_LOG="$APPIMAGE_POST_TAKEOVER_ROLLBACK_LOG"
  REUSED_APPIMAGE_PATH=$(parse_appimage_path "$APPIMAGE_UPGRADE_DIR" || true)
  if [ -z "$REUSED_APPIMAGE_PATH" ] || [ ! -x "$REUSED_APPIMAGE_PATH" ]; then
    {
      printf 'AppImage upgrade proof did not produce an executable appimage= artifact for post-takeover rollback reuse\n'
      printf 'upgrade_evidence=%s\n' "$APPIMAGE_UPGRADE_DIR"
      printf 'parsed_appimage=%s\n' "$REUSED_APPIMAGE_PATH"
    } >>"$APPIMAGE_POST_TAKEOVER_ROLLBACK_LOG"
    exit 1
  fi
  log "reusing AppImage from upgrade proof for post-takeover rollback: $REUSED_APPIMAGE_PATH"
  env AH_APPIMAGE_PATH="$REUSED_APPIMAGE_PATH" \
    "$APPIMAGE_SCRIPT_DIR/run-appimage-post-takeover-rollback-upgrade-test.sh" \
    >"$APPIMAGE_POST_TAKEOVER_ROLLBACK_LOG" 2>&1

  APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR=$(parse_line_value "evidence: " "$APPIMAGE_POST_TAKEOVER_ROLLBACK_LOG")
  APPIMAGE_POST_TAKEOVER_ROLLBACK_SOURCE=fresh
  if [ -z "$APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR" ]; then
    printf 'AppImage post-takeover rollback proof did not print an evidence line\n' >>"$APPIMAGE_POST_TAKEOVER_ROLLBACK_LOG"
    exit 1
  fi
  log "AppImage post-takeover rollback evidence dir: $APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR"
}

validate_evidence() {
  log "validating portable/AppImage nested proof evidence"
  FAILED_LOG="$HOST_LOG"
  python3 - \
    "$SUMMARY_JSON" \
    "$run_id" \
    "$EVIDENCE_DIR" \
    "$PORTABLE_DIR" \
    "$PORTABLE_SOURCE" \
    "$APPIMAGE_UPGRADE_DIR" \
    "$APPIMAGE_UPGRADE_SOURCE" \
    "$APPIMAGE_ROLLBACK_DIR" \
    "$APPIMAGE_ROLLBACK_SOURCE" \
    "$APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR" \
    "$APPIMAGE_POST_TAKEOVER_ROLLBACK_SOURCE" \
    "$REUSED_APPIMAGE_PATH" <<'PY'
import json
import os
import sys
from pathlib import Path
from typing import Any

summary_path = Path(sys.argv[1])
run_id = sys.argv[2]
gate_evidence_dir = Path(sys.argv[3]).resolve()
portable_dir = Path(sys.argv[4]).resolve()
portable_source = sys.argv[5]
appimage_upgrade_dir = Path(sys.argv[6]).resolve()
appimage_upgrade_source = sys.argv[7]
appimage_rollback_dir = Path(sys.argv[8]).resolve()
appimage_rollback_source = sys.argv[9]
appimage_post_takeover_rollback_dir = Path(sys.argv[10]).resolve()
appimage_post_takeover_rollback_source = sys.argv[11]
reused_appimage_path = sys.argv[12]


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

    def assertion_equals(self, key: str, expected: Any) -> None:
        self.check(
            f"assertions.{key}",
            self.assertions.get(key) == expected,
            f"expected {expected!r}, got {self.assertions.get(key)!r}",
        )

    def assertion_nonzero_int(self, key: str) -> None:
        value = self.assertions.get(key)
        self.check(f"assertions.{key}_nonzero", isinstance(value, int) and value != 0, repr(value))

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

    def check_env_root(self, relative: str, expected_root: str, expected_channel: str) -> None:
        text = self.read_text(relative, nonempty=True)
        self.check(f"{relative}.AH_RUNTIME_ROOT", f"AH_RUNTIME_ROOT={expected_root}" in text, expected_root)
        self.check(f"{relative}.AH_RUNTIME_ROOT_CHANNEL", f"AH_RUNTIME_ROOT_CHANNEL={expected_channel}" in text, expected_channel)

    def check_cleanup_evidence(self, plural: bool = False) -> None:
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
        self.assertion_is_true("cleanup_refused_live_old_runners" if plural else "cleanup_refused_live_old_runner")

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


def check_appimage_common(
    validator: ProofValidator,
    *,
    fresh_default_build_required: bool,
    expected_appimage_override: str = "",
    old_root_key: str = "old_runner_payload_root",
    new_root_key: str = "new_runner_payload_root",
) -> tuple[str, str, str, str]:
    validator.require_file("host.log", nonempty=True)
    appimage_build_log = validator.read_text("appimage-build.log", nonempty=True)
    validator.require_file("appimage-roots.log", nonempty=True)
    validator.require_file("appimage-roots.tree", nonempty=True)
    validator.require_file("docker.log", nonempty=True)
    validator.require_file("launcher-contract.log", nonempty=True)
    validator.require_file("versions.txt", nonempty=True)
    validator.require_file("version-n-appimage-symlink.txt", nonempty=True)
    validator.require_file("version-n-plus-one-appimage-symlink.txt", nonempty=True)
    validator.load_assertions()

    validator.assertion_is_true("appimage_roots_assembled_side_by_side")
    validator.assertion_is_true("shared_immutable_appimage_artifact")
    validator.assertion_is_true("stable_launcher_used_for_daemon_and_runners")
    validator.check("appimage_build_log_names_artifact", "appimage=" in appimage_build_log, "appimage-build.log")
    if fresh_default_build_required:
        validator.check(
            "fresh_appimage_upgrade_used_repo_pinned_nix_bundler",
            "building AppImage with repo-pinned Nix bundler" in appimage_build_log,
            "appimage-build.log",
        )
        appimage_path = ""
        for line in appimage_build_log.splitlines():
            if line.startswith("appimage="):
                appimage_path = line[len("appimage=") :]
        validator.check(
            "fresh_appimage_artifact_exists_and_is_executable",
            bool(appimage_path and Path(appimage_path).is_file() and os.access(appimage_path, os.X_OK)),
            appimage_path,
        )
    else:
        validator.check(
            "appimage_build_or_override_metadata_present",
            "building AppImage with repo-pinned Nix bundler" in appimage_build_log
            or "using AH_APPIMAGE_PATH override" in appimage_build_log,
            "appimage-build.log",
        )
    if expected_appimage_override:
        appimage_path = ""
        for line in appimage_build_log.splitlines():
            if line.startswith("appimage="):
                appimage_path = line[len("appimage=") :]
        validator.check(
            "rollback_reused_upgrade_built_appimage",
            "using AH_APPIMAGE_PATH override" in appimage_build_log and appimage_path == expected_appimage_override,
            f"expected={expected_appimage_override!r} actual={appimage_path!r}",
        )

    symlink_n = validator.read_text("version-n-appimage-symlink.txt", nonempty=True).strip()
    symlink_n_plus_one = validator.read_text("version-n-plus-one-appimage-symlink.txt", nonempty=True).strip()
    validator.check("version_n_appimage_symlink_shared", symlink_n == "/appimage/agent-harbor.AppImage", symlink_n)
    validator.check("version_n_plus_one_appimage_symlink_shared", symlink_n_plus_one == "/appimage/agent-harbor.AppImage", symlink_n_plus_one)

    return validator.check_versions_and_roots(old_root_key, new_root_key)


def validate_appimage_upgrade() -> ProofValidator:
    validator = ProofValidator("appimage_upgrade", appimage_upgrade_dir, appimage_upgrade_source)
    version_n, version_n_plus_one, old_root, new_root = check_appimage_common(
        validator,
        fresh_default_build_required=appimage_upgrade_source == "fresh",
    )
    validator.require_file("activation-store.tree", nonempty=True)
    validator.require_file("current.json", nonempty=True)
    validator.require_file("daemon.pid.json", nonempty=True)
    validator.require_file("appimage-roots.guest.tree", nonempty=True)
    validator.require_dir_with_json("live-references")
    validator.require_file("old.ahr", nonempty=True)
    validator.require_file("new.ahr", nonempty=True)
    validator.require_file("old-runner-before-upgrade.proc-exe.txt", nonempty=True)
    validator.require_file("old-runner-after-upgrade.proc-exe.txt", nonempty=True)
    validator.require_file("new-runner-after-upgrade.proc-exe.txt", nonempty=True)

    validator.assertion_is_true("old_runner_survived_activation")
    validator.assertion_is_true("daemon_handoff_observed")
    validator.assertion_ints_differ("daemon_pid_before", "daemon_pid_after")
    validator.check_manifest_root("old-runner.manifest.json", old_root, "old-appimage-upgrade-session")
    validator.check_manifest_root("new-runner.manifest.json", new_root, "new-appimage-upgrade-session")
    validator.check_current_root("current.json", new_root, "appimage")
    daemon_pid = validator.read_json("daemon.pid.json")
    validator.check("daemon.pid.version_is_n_plus_one", version_n_plus_one in str(daemon_pid.get("version", "")), repr(daemon_pid.get("version")))
    validator.check_env_root("daemon-before-upgrade.env.txt", old_root, "appimage")
    validator.check_env_root("daemon-after-upgrade.env.txt", new_root, "appimage")
    validator.check_env_root("old-runner-before-upgrade.env.txt", old_root, "appimage")
    validator.check_env_root("old-runner-after-upgrade.env.txt", old_root, "appimage")
    validator.check_env_root("new-runner-after-upgrade.env.txt", new_root, "appimage")
    validator.check_cleanup_evidence()
    validator.check("appimage_upgrade_versions_recorded", bool(version_n and version_n_plus_one), "versions from assertions")
    return validator


def validate_appimage_rollback() -> ProofValidator:
    validator = ProofValidator("appimage_rollback", appimage_rollback_dir, appimage_rollback_source)
    version_n, version_n_plus_one, old_root, new_root = check_appimage_common(
        validator,
        fresh_default_build_required=False,
        expected_appimage_override=reused_appimage_path if appimage_rollback_source == "fresh" else "",
        old_root_key="post_failure_runner_payload_root",
    )
    validator.require_file("activate-n-plus-one-fault.status", nonempty=True)
    validator.require_file("activate-n-plus-one-fault.expected-error-lines.log", nonempty=True)
    validator.require_file("activate-n-plus-one-fault.stdout.log")
    validator.require_file("activate-n-plus-one-fault.stderr.log")
    validator.require_file("activate-n-plus-one-repair.stdout.log")
    validator.require_file("activate-n-plus-one-repair.stderr.log")
    validator.require_file("current-after-failed-activation.json", nonempty=True)
    validator.require_file("current-after-repair.json", nonempty=True)
    validator.require_file("daemon-after-failed-activation.pid.json", nonempty=True)
    validator.require_file("daemon-after-repair.pid.json", nonempty=True)
    validator.require_dir_with_json("live-references-after-failed-activation")
    validator.require_dir_with_json("live-references-after-repair")
    validator.require_dir_with_json("live-references-final-pass")
    validator.require_file("old.ahr", nonempty=True)
    validator.require_file("post-failure.ahr", nonempty=True)
    validator.require_file("new.ahr", nonempty=True)

    validator.assertion_equals("fault", "before-adoption")
    validator.assertion_nonzero_int("faulted_activation_status")
    validator.assertion_is_true("faulted_activation_failed_before_successor_takeover")
    validator.assertion_is_true("current_metadata_stayed_on_n_after_fault")
    validator.assertion_is_true("daemon_pid_unchanged_after_fault")
    validator.assertion_is_true("old_runner_survived_faulted_activation")
    validator.assertion_equals("post_failure_runner_payload_root", old_root)
    validator.assertion_is_true("repair_activation_succeeded")
    validator.assertion_is_true("current_metadata_advanced_to_n_plus_one_after_repair")
    validator.assertion_is_true("daemon_handoff_observed_after_repair")
    validator.assertion_is_true("old_n_runners_survived_repair")
    validator.assertion_ints_differ("daemon_pid_before", "daemon_pid_after")
    validator.check(
        "daemon_pid_after_fault_equals_before",
        validator.assertions.get("daemon_pid_after_fault") == validator.assertions.get("daemon_pid_before"),
        f"after_fault={validator.assertions.get('daemon_pid_after_fault')!r} before={validator.assertions.get('daemon_pid_before')!r}",
    )

    fault_status_text = validator.read_text("activate-n-plus-one-fault.status", nonempty=True).strip()
    try:
        fault_status = int(fault_status_text)
    except ValueError:
        fault_status = 0
    validator.check("fault_status_file_nonzero", fault_status != 0, fault_status_text)
    validator.check_current_root("current-after-failed-activation.json", old_root, "appimage")
    validator.check_current_root("current-after-repair.json", new_root, "appimage")
    daemon_after_fault = validator.read_json("daemon-after-failed-activation.pid.json")
    daemon_after_repair = validator.read_json("daemon-after-repair.pid.json")
    validator.check("daemon_after_fault_version_is_n", version_n in str(daemon_after_fault.get("version", "")), repr(daemon_after_fault.get("version")))
    validator.check("daemon_after_repair_version_is_n_plus_one", version_n_plus_one in str(daemon_after_repair.get("version", "")), repr(daemon_after_repair.get("version")))
    validator.check(
        "daemon_after_fault_pid_equals_assertion",
        daemon_after_fault.get("pid") == validator.assertions.get("daemon_pid_before"),
        f"pid={daemon_after_fault.get('pid')!r} assertion={validator.assertions.get('daemon_pid_before')!r}",
    )
    validator.check(
        "daemon_after_repair_pid_equals_assertion",
        daemon_after_repair.get("pid") == validator.assertions.get("daemon_pid_after"),
        f"pid={daemon_after_repair.get('pid')!r} assertion={validator.assertions.get('daemon_pid_after')!r}",
    )

    validator.check_manifest_root("old-runner.manifest.json", old_root, "old-appimage-rollback-session")
    validator.check_manifest_root("post-failure-runner.manifest.json", old_root, "post-failure-appimage-rollback-session")
    validator.check_manifest_root("new-runner.manifest.json", new_root, "new-appimage-rollback-session")
    validator.check_env_root("old-runner-after-failed-activation.env.txt", old_root, "appimage")
    validator.check_env_root("post-failure-runner-before-repair.env.txt", old_root, "appimage")
    validator.check_env_root("old-runner-after-repair.env.txt", old_root, "appimage")
    validator.check_env_root("post-failure-runner-after-repair.env.txt", old_root, "appimage")
    validator.check_env_root("new-runner-after-repair.env.txt", new_root, "appimage")
    validator.check_env_root("daemon-after-failed-activation.env.txt", old_root, "appimage")
    validator.check_env_root("daemon-after-repair.env.txt", new_root, "appimage")
    validator.check_cleanup_evidence(plural=True)
    validator.check("appimage_rollback_versions_recorded", bool(version_n and version_n_plus_one), "versions from assertions")
    return validator


def validate_appimage_post_takeover_rollback() -> ProofValidator:
    validator = ProofValidator(
        "appimage_post_takeover_rollback",
        appimage_post_takeover_rollback_dir,
        appimage_post_takeover_rollback_source,
    )
    version_n, version_n_plus_one, old_root, new_root = check_appimage_common(
        validator,
        fresh_default_build_required=False,
        expected_appimage_override=reused_appimage_path if appimage_post_takeover_rollback_source == "fresh" else "",
        old_root_key="post_failure_runner_payload_root",
    )
    validator.require_file("activate-n-plus-one-fault.status", nonempty=True)
    validator.require_file("activate-n-plus-one-fault.expected-error-lines.log", nonempty=True)
    validator.require_file("activate-n-plus-one-fault.stdout.log")
    validator.require_file("activate-n-plus-one-fault.stderr.log")
    validator.require_file("activate-n-plus-one-repair.stdout.log")
    validator.require_file("activate-n-plus-one-repair.stderr.log")
    validator.require_file("current-after-failed-activation.json", nonempty=True)
    validator.require_file("current-after-repair.json", nonempty=True)
    validator.require_file("daemon-after-failed-activation.pid.json", nonempty=True)
    validator.require_file("daemon-after-post-takeover-fault.txt", nonempty=True)
    validator.require_file("daemon-after-post-takeover-fault.proc-exe.txt", nonempty=True)
    validator.require_file("daemon-after-post-takeover-fault.env.txt", nonempty=True)
    validator.require_file("daemon-after-repair.pid.json", nonempty=True)
    validator.require_dir_with_json("live-references-after-failed-activation")
    validator.require_dir_with_json("live-references-after-repair")
    validator.require_dir_with_json("live-references-final-pass")
    validator.require_file("old.ahr", nonempty=True)
    validator.require_file("post-failure.ahr", nonempty=True)
    validator.require_file("new.ahr", nonempty=True)

    validator.assertion_equals("fault", "after-successor-before-publication")
    validator.assertion_equals("fault_mode", "after-successor-before-publication")
    validator.assertion_nonzero_int("faulted_activation_status")
    validator.assertion_is_true("faulted_activation_failed_after_successor_takeover")
    validator.assertion_is_true("daemon_rollback_success_log")
    validator.assertion_is_true("post_takeover_fault_logs_reported_takeover_and_rollback_success")
    validator.assertion_is_true("current_metadata_stayed_on_n_after_fault")
    validator.assertion_is_true("daemon_version_n_after_fault")
    validator.assertion_is_true("post_takeover_fault_restored_daemon_from_new_n_process")
    validator.assertion_is_true("daemon_pid_changed_after_fault")
    validator.assertion_is_true("old_runner_survived_fault")
    validator.assertion_is_true("post_failure_runner_on_n")
    validator.assertion_equals("post_failure_runner_payload_root", old_root)
    validator.assertion_is_true("repair_activation_succeeded")
    validator.assertion_is_true("repair_to_n_plus_one")
    validator.assertion_is_true("current_metadata_advanced_to_n_plus_one_after_repair")
    validator.assertion_is_true("daemon_handoff_observed_after_repair")
    validator.assertion_is_true("old_n_runners_survived_repair")
    validator.assertion_ints_differ("daemon_pid_before", "daemon_pid_after_fault")
    validator.assertion_ints_differ("daemon_pid_after_fault", "daemon_pid_after")

    expected_lines = validator.read_text("activate-n-plus-one-fault.expected-error-lines.log", nonempty=True)
    validator.check("post_takeover_fault_log_mentions_successor_takeover", "after successor daemon takeover" in expected_lines, "activate-n-plus-one-fault.expected-error-lines.log")
    validator.check("post_takeover_fault_log_mentions_daemon_rollback_success", "daemon rollback succeeded" in expected_lines, "activate-n-plus-one-fault.expected-error-lines.log")
    fault_status_text = validator.read_text("activate-n-plus-one-fault.status", nonempty=True).strip()
    try:
        fault_status = int(fault_status_text)
    except ValueError:
        fault_status = 0
    validator.check("fault_status_file_nonzero", fault_status != 0, fault_status_text)
    validator.check_current_root("current-after-failed-activation.json", old_root, "appimage")
    validator.check_current_root("current-after-repair.json", new_root, "appimage")
    daemon_after_fault = validator.read_json("daemon-after-failed-activation.pid.json")
    daemon_after_repair = validator.read_json("daemon-after-repair.pid.json")
    validator.check("daemon_after_fault_version_is_n", version_n in str(daemon_after_fault.get("version", "")), repr(daemon_after_fault.get("version")))
    validator.check("daemon_after_repair_version_is_n_plus_one", version_n_plus_one in str(daemon_after_repair.get("version", "")), repr(daemon_after_repair.get("version")))
    validator.check(
        "daemon_after_fault_pid_equals_assertion",
        daemon_after_fault.get("pid") == validator.assertions.get("daemon_pid_after_fault"),
        f"pid={daemon_after_fault.get('pid')!r} assertion={validator.assertions.get('daemon_pid_after_fault')!r}",
    )
    validator.check(
        "daemon_after_repair_pid_equals_assertion",
        daemon_after_repair.get("pid") == validator.assertions.get("daemon_pid_after"),
        f"pid={daemon_after_repair.get('pid')!r} assertion={validator.assertions.get('daemon_pid_after')!r}",
    )

    validator.check_manifest_root("old-runner.manifest.json", old_root, "old-appimage-post-takeover-rollback-session")
    validator.check_manifest_root("post-failure-runner.manifest.json", old_root, "post-failure-appimage-post-takeover-rollback-session")
    validator.check_manifest_root("new-runner.manifest.json", new_root, "new-appimage-post-takeover-rollback-session")
    validator.check_env_root("old-runner-after-failed-activation.env.txt", old_root, "appimage")
    validator.check_env_root("post-failure-runner-before-repair.env.txt", old_root, "appimage")
    validator.check_env_root("old-runner-after-repair.env.txt", old_root, "appimage")
    validator.check_env_root("post-failure-runner-after-repair.env.txt", old_root, "appimage")
    validator.check_env_root("new-runner-after-repair.env.txt", new_root, "appimage")
    validator.check_env_root("daemon-after-post-takeover-fault.env.txt", old_root, "appimage")
    validator.check_env_root("daemon-after-repair.env.txt", new_root, "appimage")
    validator.check_cleanup_evidence(plural=True)
    validator.check("appimage_post_takeover_rollback_versions_recorded", bool(version_n and version_n_plus_one), "versions from assertions")
    return validator


validators = [
    validate_portable_tarball(),
    validate_appimage_upgrade(),
    validate_appimage_rollback(),
    validate_appimage_post_takeover_rollback(),
]

summary = {
    "schema": "agent-harbor.portable-linux-evidence-gate.v1",
    "run_id": run_id,
    "gate_evidence_dir": str(gate_evidence_dir),
    "reused_appimage_path": reused_appimage_path,
    "limits": [
        "Linux Docker portable tarball and AppImage proofs only",
        "does not claim AppImage auto-update",
        "does not claim Incus or VM restore",
        "does not claim macOS or Windows",
        "does not claim real adapter AppImage sessions",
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
  if [ -z "$APPIMAGE_UPGRADE_DIR" ]; then
    run_appimage_upgrade_proof
  fi
  if [ -z "$APPIMAGE_ROLLBACK_DIR" ]; then
    run_appimage_rollback_proof
  fi
  if [ -z "$APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR" ]; then
    run_appimage_post_takeover_rollback_proof
  fi

  log "portable_source=$PORTABLE_SOURCE portable_dir=$PORTABLE_DIR"
  log "appimage_upgrade_source=$APPIMAGE_UPGRADE_SOURCE appimage_upgrade_dir=$APPIMAGE_UPGRADE_DIR"
  log "appimage_rollback_source=$APPIMAGE_ROLLBACK_SOURCE appimage_rollback_dir=$APPIMAGE_ROLLBACK_DIR"
  log "appimage_post_takeover_rollback_source=$APPIMAGE_POST_TAKEOVER_ROLLBACK_SOURCE appimage_post_takeover_rollback_dir=$APPIMAGE_POST_TAKEOVER_ROLLBACK_DIR"
  validate_evidence

  trap - EXIT
  printf 'portable_linux_evidence_gate passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
