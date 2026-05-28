#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/prepared-guest-capabilities/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
SUMMARY_JSON="$EVIDENCE_DIR/prepared-guest-capabilities-summary.json"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'prepared_guest_capabilities failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  find "$EVIDENCE_DIR" -maxdepth 3 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
}
trap failure_report EXIT

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    printf 'missing required command: %s\n' "$1" >&2
    exit 1
  fi
}

need python3

python3 - "$REPO_ROOT" "$EVIDENCE_DIR" "$run_id" <<'PY'
import copy
import datetime as dt
import json
import os
import re
import shutil
import socket
import stat
import subprocess
import sys
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

repo_root = Path(sys.argv[1])
evidence_dir = Path(sys.argv[2])
run_id = sys.argv[3]

host_log = evidence_dir / "host.log"
capabilities_path = evidence_dir / "host-capabilities.json"
inventory_path = evidence_dir / "prepared-guest-inventory.json"
selectors_path = evidence_dir / "selectors.json"
negative_fixtures_path = evidence_dir / "negative-fixtures.json"
validator_log_path = evidence_dir / "validator.log"
summary_path = evidence_dir / "prepared-guest-capabilities-summary.json"
probe_dir = evidence_dir / "probes"
probe_dir.mkdir(parents=True, exist_ok=True)


def now() -> str:
    return (
        dt.datetime.now(dt.timezone.utc)
        .isoformat(timespec="seconds")
        .replace("+00:00", "Z")
    )


def log(message: str) -> None:
    with host_log.open("a", encoding="utf-8") as f:
        f.write(f"{now()} {message}\n")


def write_json(path: Path, value: Any) -> None:
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def probe_command(key: str, command: list[str], timeout: int = 8) -> dict[str, Any]:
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
        record.update(
            {
                "status": None,
                "success": False,
                "timed_out": False,
                "reason": f"{command[0]} command not found",
            }
        )
        return record

    try:
        output = subprocess.run(
            command,
            capture_output=True,
            check=False,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        stdout = exc.stdout or ""
        stderr = exc.stderr or ""
        stdout_path.write_text(stdout, encoding="utf-8")
        stderr_path.write_text(stderr + f"\ncommand timed out after {timeout}s\n", encoding="utf-8")
        record.update(
            {
                "status": None,
                "success": False,
                "timed_out": True,
                "reason": f"{key} timed out after {timeout}s",
            }
        )
        return record
    except OSError as exc:
        stdout_path.write_text("", encoding="utf-8")
        stderr_path.write_text(f"{exc}\n", encoding="utf-8")
        record.update(
            {
                "status": None,
                "success": False,
                "timed_out": False,
                "reason": str(exc),
            }
        )
        return record

    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    record.update(
        {
            "status": output.returncode,
            "success": output.returncode == 0,
            "timed_out": False,
            "stdout_excerpt": output.stdout[:800],
            "stderr_excerpt": output.stderr[:800],
        }
    )
    if output.returncode != 0:
        record["reason"] = f"{key} exited with status {output.returncode}"
    return record


def unavailable_probe_record(key: str, reason: str) -> dict[str, Any]:
    stdout_path = probe_dir / f"{key}.stdout.log"
    stderr_path = probe_dir / f"{key}.stderr.log"
    stdout_path.write_text("", encoding="utf-8")
    stderr_path.write_text(reason + "\n", encoding="utf-8")
    return {
        "key": key,
        "command": [],
        "path": None,
        "present": False,
        "stdout_log": str(stdout_path.relative_to(evidence_dir)),
        "stderr_log": str(stderr_path.relative_to(evidence_dir)),
        "status": None,
        "success": False,
        "timed_out": False,
        "reason": reason,
    }


def probe_incus_daemon() -> tuple[dict[str, Any], dict[str, dict[str, Any]]]:
    candidates = [
        (
            "incus_project_list",
            "incus-project-list",
            ["incus", "project", "list", "--format=json"],
        ),
        (
            "incus_info_json",
            "incus-info-json",
            ["incus", "info", "--format", "json"],
        ),
        (
            "incus_info_plain",
            "incus-info-plain",
            ["incus", "info"],
        ),
    ]
    attempts: dict[str, dict[str, Any]] = {}
    failure_reasons: list[str] = []
    for command_key, probe_key, command in candidates:
        record = probe_command(probe_key, command)
        attempts[command_key] = record
        if record["success"]:
            return (
                {
                    "success": True,
                    "selected_command": command,
                    "selected_command_key": command_key,
                    "selected_probe_key": probe_key,
                    "stdout_log": record["stdout_log"],
                    "stderr_log": record["stderr_log"],
                    "attempted_command_keys": list(attempts),
                    "failure_reasons": failure_reasons,
                },
                attempts,
            )
        failure_reasons.append(f"{probe_key}: {record.get('reason', 'failed')}")
        if not record["present"]:
            break

    return (
        {
            "success": False,
            "selected_command": None,
            "selected_command_key": None,
            "selected_probe_key": None,
            "stdout_log": None,
            "stderr_log": None,
            "attempted_command_keys": list(attempts),
            "failure_reasons": failure_reasons,
        },
        attempts,
    )


def probe_tcp_endpoint(key: str, endpoint: str, default_port: int, timeout: int = 5) -> dict[str, Any]:
    stdout_path = probe_dir / f"{key}.stdout.log"
    stderr_path = probe_dir / f"{key}.stderr.log"
    parsed = urlparse(endpoint if "://" in endpoint else f"//{endpoint}")
    host = parsed.hostname
    port = parsed.port or default_port
    record: dict[str, Any] = {
        "key": key,
        "endpoint": endpoint,
        "host": host,
        "port": port,
        "stdout_log": str(stdout_path.relative_to(evidence_dir)),
        "stderr_log": str(stderr_path.relative_to(evidence_dir)),
    }
    if not host:
        stdout_path.write_text("", encoding="utf-8")
        stderr_path.write_text(f"could not parse host from endpoint {endpoint!r}\n", encoding="utf-8")
        record.update({"success": False, "reason": "endpoint host could not be parsed"})
        return record
    try:
        with socket.create_connection((host, port), timeout=timeout):
            pass
    except OSError as exc:
        stdout_path.write_text("", encoding="utf-8")
        stderr_path.write_text(f"{exc}\n", encoding="utf-8")
        record.update({"success": False, "reason": str(exc)})
        return record
    stdout_path.write_text(f"connected to {host}:{port}\n", encoding="utf-8")
    stderr_path.write_text("", encoding="utf-8")
    record.update({"success": True, "reason": ""})
    return record


def kvm_probe() -> dict[str, Any]:
    path = Path("/dev/kvm")
    result: dict[str, Any] = {
        "path": str(path),
        "exists": path.exists(),
        "readable": os.access(path, os.R_OK),
        "writable": os.access(path, os.W_OK),
        "is_char_device": False,
    }
    if path.exists():
        try:
            mode = path.stat().st_mode
            result["is_char_device"] = stat.S_ISCHR(mode)
        except OSError as exc:
            result["stat_error"] = str(exc)
    reasons = []
    if not result["exists"]:
        reasons.append("/dev/kvm does not exist")
    if result["exists"] and not result["is_char_device"]:
        reasons.append("/dev/kvm is not a character device")
    if result["exists"] and not result["readable"]:
        reasons.append("/dev/kvm is not readable by this user")
    if result["exists"] and not result["writable"]:
        reasons.append("/dev/kvm is not writable by this user")
    result["available"] = not reasons
    result["reasons"] = reasons
    return result


def backend_status(
    available: bool, reasons: list[str], evidence_refs: list[str]
) -> dict[str, Any]:
    return {
        "available": available,
        "reasons": reasons,
        "evidence_refs": evidence_refs,
    }


def collect_capabilities() -> dict[str, Any]:
    log("probing host prepared-guest capabilities")
    commands = {
        "docker_version": probe_command("docker-version", ["docker", "--version"]),
        "docker_info": probe_command(
            "docker-info", ["docker", "info", "--format", "{{json .ServerVersion}}"]
        ),
        "incus_version": probe_command("incus-version", ["incus", "version"]),
        "qemu_version": probe_command("qemu-version", ["qemu-system-x86_64", "--version"]),
        "virsh_version": probe_command("virsh-version", ["virsh", "--version"]),
        "virsh_list": probe_command(
            "virsh-list", ["virsh", "-c", "qemu:///system", "list", "--all", "--name"]
        ),
        "ssh_version": probe_command("ssh-version", ["ssh", "-V"]),
        "pwsh_version": probe_command(
            "pwsh-version", ["pwsh", "-NoProfile", "-Command", "$PSVersionTable.PSVersion.ToString()"]
        ),
        "powershell_version": probe_command(
            "powershell-version",
            ["powershell", "-NoProfile", "-Command", "$PSVersionTable.PSVersion.ToString()"],
        ),
        "winrs_help": probe_command("winrs-help", ["winrs", "/?"]),
        "evil_winrm_help": probe_command("evil-winrm-help", ["evil-winrm", "--help"]),
    }
    incus_daemon_probe, incus_daemon_commands = probe_incus_daemon()
    commands.update(incus_daemon_commands)
    kvm = kvm_probe()

    docker_reasons = []
    if not commands["docker_version"]["present"]:
        docker_reasons.append("docker command not found")
    elif not commands["docker_info"]["success"]:
        docker_reasons.append("docker info did not succeed")
    docker_available = not docker_reasons

    incus_reasons = []
    if not commands["incus_version"]["present"]:
        incus_reasons.append("incus command not found")
    elif not incus_daemon_probe["success"]:
        details = "; ".join(incus_daemon_probe["failure_reasons"])
        incus_reasons.append(f"Incus daemon probe did not succeed: {details}")
    incus_available = not incus_reasons
    incus_evidence_refs = []
    if commands["incus_version"]["success"]:
        incus_evidence_refs.append("probes/incus-version.stdout.log")
    if incus_daemon_probe["success"]:
        incus_evidence_refs.append(incus_daemon_probe["stdout_log"])

    qemu_reasons = []
    if not commands["qemu_version"]["present"]:
        qemu_reasons.append("qemu-system-x86_64 command not found")
    elif not commands["qemu_version"]["success"]:
        qemu_reasons.append("qemu-system-x86_64 --version did not succeed")
    qemu_reasons.extend(kvm["reasons"])
    if not commands["virsh_version"]["present"]:
        qemu_reasons.append("virsh command not found for libvirt snapshot control")
    elif not commands["virsh_list"]["success"]:
        qemu_reasons.append("virsh qemu:///system list did not succeed")
    if not commands["ssh_version"]["present"]:
        qemu_reasons.append("ssh command not found for VM remote execution")
    qemu_available = not qemu_reasons

    ssh_present = bool(commands["ssh_version"]["present"])
    ssh_options = [
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        f"UserKnownHostsFile={probe_dir / 'known_hosts'}",
    ]

    macos_host = os.environ.get("AH_PREPARED_GUEST_MACOS_HOST", "")
    if ssh_present and macos_host:
        macos_probe = probe_command(
            "macos-ssh-host",
            ["ssh", *ssh_options, macos_host, "uname", "-s"],
            timeout=12,
        )
    else:
        macos_probe = unavailable_probe_record(
            "macos-ssh-host",
            "macOS SSH host profile was not probed because ssh or AH_PREPARED_GUEST_MACOS_HOST is unavailable",
        )
    macos_reasons = []
    if not ssh_present:
        macos_reasons.append("ssh command not found for macOS host profile")
    if not macos_host:
        macos_reasons.append("AH_PREPARED_GUEST_MACOS_HOST is not set")
    if ssh_present and macos_host and not macos_probe["success"]:
        macos_reasons.append("macOS SSH host profile probe did not succeed")
    macos_available = not macos_reasons

    windows_ssh_host = os.environ.get("AH_PREPARED_GUEST_WINDOWS_SSH_HOST", "")
    if ssh_present and windows_ssh_host:
        windows_ssh_probe = probe_command(
            "windows-ssh-host",
            [
                "ssh",
                *ssh_options,
                windows_ssh_host,
                "powershell.exe",
                "-NoProfile",
                "-Command",
                "$PSVersionTable.PSVersion.ToString()",
            ],
            timeout=12,
        )
    else:
        windows_ssh_probe = unavailable_probe_record(
            "windows-ssh-host",
            "Windows SSH host profile was not probed because ssh or AH_PREPARED_GUEST_WINDOWS_SSH_HOST is unavailable",
        )
    windows_ssh_reasons = []
    if not ssh_present:
        windows_ssh_reasons.append("ssh command not found for Windows SSH host profile")
    if not windows_ssh_host:
        windows_ssh_reasons.append("AH_PREPARED_GUEST_WINDOWS_SSH_HOST is not set")
    if ssh_present and windows_ssh_host and not windows_ssh_probe["success"]:
        windows_ssh_reasons.append("Windows SSH host profile probe did not succeed")
    windows_ssh_available = not windows_ssh_reasons

    winrm_commands = [
        key
        for key in ["pwsh_version", "powershell_version", "winrs_help", "evil_winrm_help"]
        if commands[key]["present"]
    ]
    winrm_endpoint = os.environ.get("AH_PREPARED_GUEST_WINDOWS_WINRM_ENDPOINT", "")
    if winrm_endpoint:
        winrm_endpoint_probe = probe_tcp_endpoint(
            "windows-winrm-endpoint",
            winrm_endpoint,
            default_port=5986,
        )
    else:
        winrm_endpoint_probe = unavailable_probe_record(
            "windows-winrm-endpoint",
            "AH_PREPARED_GUEST_WINDOWS_WINRM_ENDPOINT is not set",
        )
    winrm_reasons = []
    if not winrm_commands:
        winrm_reasons.append("no Windows remoting command found")
    if not winrm_endpoint:
        winrm_reasons.append("AH_PREPARED_GUEST_WINDOWS_WINRM_ENDPOINT is not set")
    if winrm_endpoint and not winrm_endpoint_probe["success"]:
        winrm_reasons.append("Windows WinRM endpoint probe did not succeed")
    winrm_available = not winrm_reasons

    capabilities = {
        "schema_version": 1,
        "run_id": run_id,
        "generated_at": now(),
        "commands": commands,
        "devices": {"/dev/kvm": kvm},
        "configured_profiles": {
            "macos_ssh_host": bool(macos_host),
            "windows_ssh_host": bool(windows_ssh_host),
            "windows_winrm_endpoint": bool(winrm_endpoint),
        },
        "remote_probes": {
            "macos_ssh_host": macos_probe,
            "windows_ssh_host": windows_ssh_probe,
            "windows_winrm_endpoint": winrm_endpoint_probe,
        },
        "backend_probe_selection": {
            "incus": incus_daemon_probe,
        },
        "backends": {
            "docker": backend_status(
                docker_available,
                docker_reasons,
                ["probes/docker-version.stdout.log", "probes/docker-info.stdout.log"],
            ),
            "incus": backend_status(
                incus_available,
                incus_reasons,
                incus_evidence_refs
                if incus_available
                else [
                    "probes/incus-version.stdout.log",
                    *[
                        commands[key]["stdout_log"]
                        for key in incus_daemon_probe["attempted_command_keys"]
                    ],
                    *[
                        commands[key]["stderr_log"]
                        for key in incus_daemon_probe["attempted_command_keys"]
                    ],
                ],
            ),
            "qemu-vm": backend_status(
                qemu_available,
                qemu_reasons,
                [
                    "probes/qemu-version.stdout.log",
                    "probes/virsh-version.stdout.log",
                    "probes/virsh-list.stdout.log",
                    "probes/ssh-version.stderr.log",
                ],
            ),
            "macos-ssh-host": backend_status(
                macos_available,
                macos_reasons,
                [
                    "probes/ssh-version.stderr.log",
                    "probes/macos-ssh-host.stdout.log",
                    "probes/macos-ssh-host.stderr.log",
                ],
            ),
            "windows-ssh-host": backend_status(
                windows_ssh_available,
                windows_ssh_reasons,
                [
                    "probes/ssh-version.stderr.log",
                    "probes/windows-ssh-host.stdout.log",
                    "probes/windows-ssh-host.stderr.log",
                ],
            ),
            "windows-winrm-host": backend_status(
                winrm_available,
                winrm_reasons,
                [
                    *[f"probes/{key.replace('_', '-')}.stdout.log" for key in winrm_commands],
                    "probes/windows-winrm-endpoint.stdout.log",
                    "probes/windows-winrm-endpoint.stderr.log",
                ],
            ),
        },
    }
    return capabilities


REQUIRED_LABELS = {
    "backend",
    "os",
    "arch",
    "package_family",
    "platform_family",
    "remote_execution_mode",
    "requires_systemd",
    "requires_fuse",
}

BACKENDS = {
    "docker",
    "incus",
    "qemu-vm",
    "macos-ssh-host",
    "windows-ssh-host",
    "windows-winrm-host",
}

BASE_ARTIFACT_PATTERNS = {
    "docker": re.compile(
        r"^docker-image:[^@]+@agent-harbor-fingerprint:sha256-[0-9a-f]{64}$"
    ),
    "incus": re.compile(
        r"^(incus-image:[^@]+@sha256:[0-9a-f]{64}|incus-snapshot:[A-Za-z0-9._/-]+@[A-Za-z0-9._-]+)$"
    ),
    "qemu-vm": re.compile(r"^vm-snapshot:libvirt/[A-Za-z0-9._-]+@[A-Za-z0-9._-]+$"),
    "macos-ssh-host": re.compile(r"^host-profile:macos/[A-Za-z0-9._-]+$"),
    "windows-ssh-host": re.compile(r"^host-profile:windows/[A-Za-z0-9._-]+$"),
    "windows-winrm-host": re.compile(r"^host-profile:windows/[A-Za-z0-9._-]+$"),
}

RESTORE_CLEANUP_MODES = {
    "docker": {
        ("create-container-from-image", "destroy-container"),
    },
    "incus": {
        ("clone-from-image", "delete-instance"),
        ("restore-snapshot", "restore-snapshot"),
    },
    "qemu-vm": {
        ("restore-vm-snapshot", "restore-vm-snapshot"),
    },
    "macos-ssh-host": {
        ("operator-restores-base-snapshot", "operator-restores-base-snapshot"),
    },
    "windows-ssh-host": {
        ("operator-restores-base-snapshot", "operator-restores-base-snapshot"),
    },
    "windows-winrm-host": {
        ("operator-restores-base-snapshot", "operator-restores-base-snapshot"),
    },
}


def runnable_fields(capabilities: dict[str, Any], backend: str, quarantined: bool = False) -> dict[str, Any]:
    status = capabilities["backends"][backend]
    reasons = list(status["reasons"])
    if quarantined:
        reasons.append("record is quarantined")
    runnable = bool(status["available"]) and not quarantined
    return {
        "runnable_claim": runnable,
        "capability_evidence_refs": list(status["evidence_refs"]) if runnable else [],
        "unavailable_reasons": [] if runnable else reasons,
    }


def record(
    capabilities: dict[str, Any],
    *,
    guest_id: str,
    backend: str,
    base_artifact_id: str,
    resource_id: str,
    restore_mode: str,
    cleanup_mode: str,
    mutable_resource: bool,
    labels: dict[str, str],
    quarantined: bool = False,
    notes: str,
) -> dict[str, Any]:
    payload = {
        "guest_id": guest_id,
        "backend": backend,
        "base_artifact_id": base_artifact_id,
        "resource_id": resource_id,
        "restore_mode": restore_mode,
        "cleanup_mode": cleanup_mode,
        "mutable_resource": mutable_resource,
        "labels": labels,
        "quarantined": quarantined,
        "operator_metadata": {
            "owner": "agent-harbor-upgrade-tests",
            "runbook": "tests/prepared-guest-capabilities/Prepared-Guest-Capability-Inventory-Test-Design.md",
            "evidence_dir": str(evidence_dir),
            "maintenance_notes": notes,
        },
    }
    payload.update(runnable_fields(capabilities, backend, quarantined=quarantined))
    return payload


def build_inventory(capabilities: dict[str, Any]) -> dict[str, Any]:
    docker_labels = {
        "backend": "docker",
        "os": "linux",
        "arch": "x86_64",
        "package_family": "deb",
        "platform_family": "native-linux",
        "remote_execution_mode": "docker-exec",
        "requires_systemd": "false",
        "requires_fuse": "false",
    }
    incus_deb_labels = {
        "backend": "incus",
        "os": "linux",
        "arch": "x86_64",
        "package_family": "deb",
        "platform_family": "native-linux",
        "remote_execution_mode": "ssh",
        "requires_systemd": "true",
        "requires_fuse": "false",
    }
    incus_rpm_labels = dict(incus_deb_labels, package_family="rpm")
    qemu_labels = {
        "backend": "qemu-vm",
        "os": "linux",
        "arch": "x86_64",
        "package_family": "nix",
        "platform_family": "nixos",
        "remote_execution_mode": "ssh",
        "requires_systemd": "true",
        "requires_fuse": "true",
    }
    macos_labels = {
        "backend": "macos-ssh-host",
        "os": "macos",
        "arch": "aarch64",
        "package_family": "homebrew",
        "platform_family": "macos",
        "remote_execution_mode": "ssh",
        "requires_systemd": "false",
        "requires_fuse": "false",
    }
    windows_ssh_labels = {
        "backend": "windows-ssh-host",
        "os": "windows",
        "arch": "x86_64",
        "package_family": "nsis",
        "platform_family": "windows",
        "remote_execution_mode": "ssh",
        "requires_systemd": "false",
        "requires_fuse": "false",
    }
    windows_winrm_labels = dict(
        windows_ssh_labels,
        backend="windows-winrm-host",
        package_family="msi",
        remote_execution_mode="winrm",
    )

    guests = [
        record(
            capabilities,
            guest_id="docker-deb-prepared-01",
            backend="docker",
            base_artifact_id=(
                "docker-image:agent-harbor/native-linux-package-base:deb-contract"
                "@agent-harbor-fingerprint:sha256-"
                "1111111111111111111111111111111111111111111111111111111111111111"
            ),
            resource_id="docker-image:agent-harbor/native-linux-package-base:deb-contract",
            restore_mode="create-container-from-image",
            cleanup_mode="destroy-container",
            mutable_resource=False,
            labels=docker_labels,
            notes="Maintained Docker image; tests create disposable containers.",
        ),
        record(
            capabilities,
            guest_id="incus-ubuntu-deb-image-02",
            backend="incus",
            base_artifact_id=(
                "incus-image:agent-harbor/ubuntu-24.04/deb-systemd@sha256:"
                "2222222222222222222222222222222222222222222222222222222222222222"
            ),
            resource_id="incus-instance:agent-harbor-upgrade-deb-02",
            restore_mode="clone-from-image",
            cleanup_mode="delete-instance",
            mutable_resource=True,
            labels=incus_deb_labels,
            notes="Incus image clone contract; actual clone executor is a later milestone.",
        ),
        record(
            capabilities,
            guest_id="incus-ubuntu-deb-snapshot-01",
            backend="incus",
            base_artifact_id="incus-snapshot:agent-harbor/ubuntu-deb-systemd@base-20260528",
            resource_id="incus-instance:agent-harbor-upgrade-deb-01",
            restore_mode="restore-snapshot",
            cleanup_mode="restore-snapshot",
            mutable_resource=True,
            labels=incus_deb_labels,
            notes="Incus snapshot restore contract; actual restore executor is a later milestone.",
        ),
        record(
            capabilities,
            guest_id="incus-fedora-rpm-quarantined-01",
            backend="incus",
            base_artifact_id="incus-snapshot:agent-harbor/fedora-rpm-systemd@base-20260528",
            resource_id="incus-instance:agent-harbor-upgrade-rpm-01",
            restore_mode="restore-snapshot",
            cleanup_mode="restore-snapshot",
            mutable_resource=True,
            labels=incus_rpm_labels,
            quarantined=True,
            notes="Quarantine fixture proving matching records are not available while dirty.",
        ),
        record(
            capabilities,
            guest_id="qemu-nixos-upgrade-01",
            backend="qemu-vm",
            base_artifact_id="vm-snapshot:libvirt/agent-harbor-nixos-upgrade@base-20260528",
            resource_id="libvirt-domain:agent-harbor-nixos-upgrade-01",
            restore_mode="restore-vm-snapshot",
            cleanup_mode="restore-vm-snapshot",
            mutable_resource=True,
            labels=qemu_labels,
            notes="QEMU/libvirt VM snapshot contract; actual VM restore is a later milestone.",
        ),
        record(
            capabilities,
            guest_id="macos-sonoma-ssh-host-01",
            backend="macos-ssh-host",
            base_artifact_id="host-profile:macos/sonoma-aarch64-homebrew-01",
            resource_id="ssh://agent@macos-ah-upgrade-01.local",
            restore_mode="operator-restores-base-snapshot",
            cleanup_mode="operator-restores-base-snapshot",
            mutable_resource=True,
            labels=macos_labels,
            notes="Prepared macOS host profile; operator snapshot restore is outside this test.",
        ),
        record(
            capabilities,
            guest_id="windows-11-ssh-host-01",
            backend="windows-ssh-host",
            base_artifact_id="host-profile:windows/win11-x86_64-nsis-ssh-01",
            resource_id="ssh://agent@windows-ah-upgrade-ssh-01",
            restore_mode="operator-restores-base-snapshot",
            cleanup_mode="operator-restores-base-snapshot",
            mutable_resource=True,
            labels=windows_ssh_labels,
            notes="Prepared Windows SSH host profile; package upgrade execution is later.",
        ),
        record(
            capabilities,
            guest_id="windows-11-winrm-host-01",
            backend="windows-winrm-host",
            base_artifact_id="host-profile:windows/win11-x86_64-msi-winrm-01",
            resource_id="winrm://windows-ah-upgrade-winrm-01:5986",
            restore_mode="operator-restores-base-snapshot",
            cleanup_mode="operator-restores-base-snapshot",
            mutable_resource=True,
            labels=windows_winrm_labels,
            notes="Prepared Windows WinRM host profile; package upgrade execution is later.",
        ),
    ]

    selectors = [
        {
            "name": "docker_deb_exact",
            "requirements": docker_labels,
            "expected_guest_ids": ["docker-deb-prepared-01"],
        },
        {
            "name": "incus_deb_pool_exact",
            "requirements": incus_deb_labels,
            "expected_guest_ids": ["incus-ubuntu-deb-image-02", "incus-ubuntu-deb-snapshot-01"],
        },
        {
            "name": "incus_rpm_quarantine_excludes",
            "requirements": incus_rpm_labels,
            "expected_guest_ids": [],
        },
        {
            "name": "qemu_nixos_exact",
            "requirements": qemu_labels,
            "expected_guest_ids": ["qemu-nixos-upgrade-01"],
        },
        {
            "name": "macos_homebrew_exact",
            "requirements": macos_labels,
            "expected_guest_ids": ["macos-sonoma-ssh-host-01"],
        },
        {
            "name": "windows_nsis_ssh_exact",
            "requirements": windows_ssh_labels,
            "expected_guest_ids": ["windows-11-ssh-host-01"],
        },
        {
            "name": "windows_msi_winrm_exact",
            "requirements": windows_winrm_labels,
            "expected_guest_ids": ["windows-11-winrm-host-01"],
        },
    ]

    return {
        "schema_version": 1,
        "run_id": run_id,
        "generated_at": now(),
        "guests": guests,
        "selectors": selectors,
    }


class Validator:
    def __init__(self, capabilities: dict[str, Any]) -> None:
        self.capabilities = capabilities
        self.known_evidence = {
            path
            for status in capabilities["backends"].values()
            for path in status.get("evidence_refs", [])
        }

    def validate(self, inventory: dict[str, Any]) -> dict[str, Any]:
        errors: list[dict[str, Any]] = []
        record_statuses: list[dict[str, Any]] = []
        guests = inventory.get("guests")
        selectors = inventory.get("selectors", [])
        if not isinstance(guests, list):
            return {
                "errors": [{"code": "guests_not_list", "message": "guests must be a list"}],
                "record_statuses": [],
                "selector_results": [],
            }

        seen_guest_ids: set[str] = set()
        mutable_by_labels: dict[tuple[tuple[str, str], ...], list[dict[str, Any]]] = {}
        mutable_by_resource_id: dict[str, list[dict[str, Any]]] = {}

        for index, guest in enumerate(guests):
            context = str(guest.get("guest_id", f"index:{index}")) if isinstance(guest, dict) else f"index:{index}"
            if not isinstance(guest, dict):
                errors.append({"code": "record_not_object", "record": context, "message": "record is not an object"})
                continue
            for field in [
                "guest_id",
                "backend",
                "base_artifact_id",
                "resource_id",
                "restore_mode",
                "cleanup_mode",
                "mutable_resource",
                "labels",
                "operator_metadata",
                "runnable_claim",
                "capability_evidence_refs",
                "unavailable_reasons",
            ]:
                if field not in guest:
                    errors.append({"code": "missing_field", "record": context, "message": f"missing {field}"})

            guest_id = guest.get("guest_id")
            backend = guest.get("backend")
            labels = guest.get("labels")
            operator = guest.get("operator_metadata")
            if isinstance(guest_id, str) and guest_id:
                if guest_id in seen_guest_ids:
                    errors.append({"code": "duplicate_guest_id", "record": context, "message": guest_id})
                seen_guest_ids.add(guest_id)
            else:
                errors.append({"code": "invalid_guest_id", "record": context, "message": repr(guest_id)})

            if backend not in BACKENDS:
                errors.append({"code": "unknown_backend", "record": context, "message": repr(backend)})
            else:
                base_artifact_id = guest.get("base_artifact_id")
                pattern = BASE_ARTIFACT_PATTERNS[backend]
                if not isinstance(base_artifact_id, str) or not pattern.match(base_artifact_id):
                    errors.append(
                        {
                            "code": "invalid_base_artifact_id",
                            "record": context,
                            "message": repr(base_artifact_id),
                        }
                    )
                restore_cleanup = (guest.get("restore_mode"), guest.get("cleanup_mode"))
                if restore_cleanup not in RESTORE_CLEANUP_MODES[backend]:
                    errors.append(
                        {
                            "code": "invalid_restore_cleanup_mode",
                            "record": context,
                            "message": repr(restore_cleanup),
                        }
                    )

            if not isinstance(guest.get("resource_id"), str) or not guest.get("resource_id"):
                errors.append({"code": "invalid_resource_id", "record": context, "message": repr(guest.get("resource_id"))})

            if not isinstance(labels, dict):
                errors.append({"code": "invalid_labels", "record": context, "message": "labels must be an object"})
                labels = {}
            missing_labels = sorted(REQUIRED_LABELS - set(labels))
            if missing_labels:
                errors.append({"code": "missing_label", "record": context, "message": ",".join(missing_labels)})
            if isinstance(backend, str) and labels.get("backend") != backend:
                errors.append(
                    {
                        "code": "backend_label_mismatch",
                        "record": context,
                        "message": f"label={labels.get('backend')!r} backend={backend!r}",
                    }
                )
            for key, value in labels.items():
                if not isinstance(key, str) or not isinstance(value, str):
                    errors.append(
                        {
                            "code": "non_string_label",
                            "record": context,
                            "message": f"{key!r}={value!r}",
                        }
                    )

            if not isinstance(operator, dict):
                errors.append({"code": "invalid_operator_metadata", "record": context, "message": "operator_metadata must be an object"})
            else:
                for field in ["owner", "runbook", "evidence_dir", "maintenance_notes"]:
                    if not operator.get(field):
                        errors.append(
                            {
                                "code": "missing_operator_metadata",
                                "record": context,
                                "message": field,
                            }
                        )

            if guest.get("mutable_resource") is True and isinstance(labels, dict):
                key = tuple(sorted((str(k), str(v)) for k, v in labels.items()))
                mutable_by_labels.setdefault(key, []).append(guest)
                resource_id = guest.get("resource_id")
                if isinstance(resource_id, str) and resource_id:
                    mutable_by_resource_id.setdefault(resource_id, []).append(guest)

            runnable_claim = guest.get("runnable_claim")
            evidence_refs = guest.get("capability_evidence_refs")
            unavailable_reasons = guest.get("unavailable_reasons")
            quarantined = bool(guest.get("quarantined"))
            backend_capability = self.capabilities["backends"].get(str(backend), {})
            backend_available = bool(backend_capability.get("available"))

            if not isinstance(runnable_claim, bool):
                errors.append({"code": "invalid_runnable_claim", "record": context, "message": repr(runnable_claim)})
            if not isinstance(evidence_refs, list) or not all(isinstance(ref, str) for ref in evidence_refs):
                errors.append({"code": "invalid_capability_evidence_refs", "record": context, "message": repr(evidence_refs)})
                evidence_refs = []
            if not isinstance(unavailable_reasons, list) or not all(isinstance(reason, str) for reason in unavailable_reasons):
                errors.append({"code": "invalid_unavailable_reasons", "record": context, "message": repr(unavailable_reasons)})
                unavailable_reasons = []

            if runnable_claim is True:
                if quarantined:
                    errors.append({"code": "quarantined_record_claimed_runnable", "record": context, "message": "quarantined"})
                if not backend_available:
                    errors.append(
                        {
                            "code": "runnable_claim_without_backend_capability",
                            "record": context,
                            "message": repr(backend_capability.get("reasons", [])),
                        }
                    )
                if not evidence_refs:
                    errors.append({"code": "runnable_claim_without_evidence", "record": context, "message": "empty evidence refs"})
                for ref in evidence_refs:
                    if ref not in self.known_evidence:
                        errors.append(
                            {
                                "code": "runnable_claim_unknown_evidence_ref",
                                "record": context,
                                "message": ref,
                            }
                        )
                    elif not (evidence_dir / ref).exists():
                        errors.append(
                            {
                                "code": "runnable_claim_missing_evidence_file",
                                "record": context,
                                "message": ref,
                            }
                        )
            else:
                if not backend_available and not unavailable_reasons:
                    errors.append(
                        {
                            "code": "unavailable_record_missing_reason",
                            "record": context,
                            "message": "backend unavailable but reasons empty",
                        }
                    )
                if quarantined and not any("quarantined" in reason for reason in unavailable_reasons):
                    errors.append(
                        {
                            "code": "quarantined_record_missing_reason",
                            "record": context,
                            "message": repr(unavailable_reasons),
                        }
                    )

            record_statuses.append(
                {
                    "guest_id": context,
                    "backend": backend,
                    "quarantined": quarantined,
                    "backend_available": backend_available,
                    "runnable_claim": runnable_claim,
                    "unavailable_reasons": unavailable_reasons,
                }
            )

        for labels_key, records in mutable_by_labels.items():
            if len(records) < 2:
                continue
            guest_ids = [record.get("guest_id") for record in records]
            resource_ids = [record.get("resource_id") for record in records]
            if len(set(guest_ids)) != len(guest_ids) or len(set(resource_ids)) != len(resource_ids):
                errors.append(
                    {
                        "code": "duplicate_mutable_resource",
                        "labels": dict(labels_key),
                        "guest_ids": guest_ids,
                        "resource_ids": resource_ids,
                        "message": "mutable records with identical labels must have distinct guest_id and resource_id",
                    }
                )

        for resource_id, records in mutable_by_resource_id.items():
            if len(records) < 2:
                continue
            errors.append(
                {
                    "code": "duplicate_mutable_resource",
                    "resource_id": resource_id,
                    "guest_ids": [record.get("guest_id") for record in records],
                    "message": "mutable resource_id must be unique across all prepared guest records",
                }
            )

        selector_results = []
        if not isinstance(selectors, list):
            errors.append({"code": "selectors_not_list", "message": "selectors must be a list"})
            selectors = []
        for selector in selectors:
            name = str(selector.get("name", "<unnamed>")) if isinstance(selector, dict) else "<invalid>"
            requirements = selector.get("requirements") if isinstance(selector, dict) else None
            expected = selector.get("expected_guest_ids") if isinstance(selector, dict) else None
            if not isinstance(requirements, dict) or not all(
                isinstance(key, str) and isinstance(value, str) for key, value in requirements.items()
            ):
                errors.append({"code": "invalid_selector_requirements", "selector": name, "message": repr(requirements)})
                continue
            if not isinstance(expected, list) or not all(isinstance(item, str) for item in expected):
                errors.append({"code": "invalid_selector_expected_guest_ids", "selector": name, "message": repr(expected)})
                continue
            matched = []
            for guest in guests:
                if not isinstance(guest, dict) or guest.get("quarantined"):
                    continue
                labels = guest.get("labels", {})
                if not isinstance(labels, dict):
                    continue
                if all(labels.get(key) == value for key, value in requirements.items()):
                    matched.append(str(guest.get("guest_id")))
            matched.sort()
            expected_sorted = sorted(expected)
            selector_results.append(
                {
                    "name": name,
                    "requirements": requirements,
                    "expected_guest_ids": expected_sorted,
                    "matched_guest_ids": matched,
                    "status": "passed" if matched == expected_sorted else "failed",
                }
            )
            if matched != expected_sorted:
                errors.append(
                    {
                        "code": "selector_mismatch",
                        "selector": name,
                        "message": f"expected {expected_sorted}, got {matched}",
                    }
                )

        return {
            "errors": errors,
            "record_statuses": record_statuses,
            "selector_results": selector_results,
        }


def build_negative_fixtures(
    valid_inventory: dict[str, Any], capabilities: dict[str, Any]
) -> list[dict[str, Any]]:
    def fixture_inventory(
        guests: list[dict[str, Any]], selectors: list[dict[str, Any]] | None = None
    ) -> dict[str, Any]:
        return {
            "schema_version": 1,
            "run_id": run_id,
            "generated_at": now(),
            "guests": guests,
            "selectors": selectors or [],
        }

    base_guest = copy.deepcopy(valid_inventory["guests"][0])
    missing_field_guest = copy.deepcopy(base_guest)
    del missing_field_guest["guest_id"]
    missing_field = fixture_inventory([missing_field_guest])

    unknown_backend_guest = copy.deepcopy(base_guest)
    unknown_backend_guest["backend"] = "hypervisor-x"
    unknown_backend_guest["labels"]["backend"] = "hypervisor-x"
    unknown_backend = fixture_inventory([unknown_backend_guest])

    invalid_base_guest = copy.deepcopy(base_guest)
    invalid_base_guest["base_artifact_id"] = "docker-image:missing-fingerprint"
    invalid_base = fixture_inventory([invalid_base_guest])

    invalid_base_by_backend = []
    for guest in valid_inventory["guests"]:
        invalid_guest = copy.deepcopy(guest)
        guest_name = str(invalid_guest["guest_id"]).replace("-", "_")
        invalid_guest["base_artifact_id"] = f"invalid-artifact-for-{guest_name}"
        invalid_base_by_backend.append(
            {
                "name": f"invalid_base_artifact_id_{guest_name}",
                "expected_error_codes": ["invalid_base_artifact_id"],
                "inventory": fixture_inventory([invalid_guest]),
            }
        )

    duplicate_a = copy.deepcopy(valid_inventory["guests"][1])
    duplicate_b = copy.deepcopy(valid_inventory["guests"][2])
    duplicate_b["guest_id"] = duplicate_a["guest_id"]
    duplicate_b["resource_id"] = duplicate_a["resource_id"]
    duplicate_mutable = fixture_inventory([duplicate_a, duplicate_b])

    duplicate_cross_selector_a = copy.deepcopy(valid_inventory["guests"][1])
    duplicate_cross_selector_b = copy.deepcopy(valid_inventory["guests"][1])
    duplicate_cross_selector_b["guest_id"] = "incus-ubuntu-apk-same-resource-03"
    duplicate_cross_selector_b["labels"]["package_family"] = "apk"
    duplicate_cross_selector = fixture_inventory(
        [duplicate_cross_selector_a, duplicate_cross_selector_b]
    )

    selector_mismatch = fixture_inventory(
        [copy.deepcopy(base_guest)],
        [
            {
                "name": "bad_selector_claims_wrong_record",
                "requirements": valid_inventory["selectors"][0]["requirements"],
                "expected_guest_ids": ["not-the-docker-record"],
            }
        ],
    )

    quarantined_selector = fixture_inventory(
        [copy.deepcopy(valid_inventory["guests"][3])],
        [
            {
                "name": "bad_selector_includes_quarantined_record",
                "requirements": valid_inventory["selectors"][2]["requirements"],
                "expected_guest_ids": ["incus-fedora-rpm-quarantined-01"],
            }
        ],
    )

    runnable_without_evidence_guest = copy.deepcopy(base_guest)
    runnable_without_evidence_guest["runnable_claim"] = True
    runnable_without_evidence_guest["capability_evidence_refs"] = []
    runnable_without_evidence = fixture_inventory([runnable_without_evidence_guest])

    runnable_without_backend_capability_guest = copy.deepcopy(base_guest)
    runnable_without_backend_capability_guest["runnable_claim"] = True
    runnable_without_backend_capability_guest["capability_evidence_refs"] = list(
        capabilities["backends"]["docker"]["evidence_refs"]
    )
    runnable_without_backend_capability_guest["unavailable_reasons"] = []
    unavailable_docker_capabilities = copy.deepcopy(capabilities)
    unavailable_docker_capabilities["backends"]["docker"]["available"] = False
    unavailable_docker_capabilities["backends"]["docker"]["reasons"] = [
        "synthetic unavailable backend for fail-closed runnable-claim fixture"
    ]
    runnable_without_backend_capability = fixture_inventory(
        [runnable_without_backend_capability_guest]
    )

    return [
        {
            "name": "missing_required_field",
            "expected_error_codes": ["missing_field", "invalid_guest_id"],
            "inventory": missing_field,
        },
        {
            "name": "unknown_backend_name",
            "expected_error_codes": ["unknown_backend"],
            "inventory": unknown_backend,
        },
        {
            "name": "invalid_base_artifact_id",
            "expected_error_codes": ["invalid_base_artifact_id"],
            "inventory": invalid_base,
        },
        *invalid_base_by_backend,
        {
            "name": "duplicate_mutable_resource",
            "expected_error_codes": ["duplicate_guest_id", "duplicate_mutable_resource"],
            "inventory": duplicate_mutable,
        },
        {
            "name": "duplicate_mutable_resource_across_selectors",
            "expected_error_codes": ["duplicate_mutable_resource"],
            "inventory": duplicate_cross_selector,
        },
        {
            "name": "selector_mismatch",
            "expected_error_codes": ["selector_mismatch"],
            "inventory": selector_mismatch,
        },
        {
            "name": "quarantined_record_selected_as_available",
            "expected_error_codes": ["selector_mismatch"],
            "inventory": quarantined_selector,
        },
        {
            "name": "runnable_claim_without_evidence",
            "expected_error_codes": ["runnable_claim_without_evidence"],
            "inventory": runnable_without_evidence,
        },
        {
            "name": "runnable_claim_without_backend_capability",
            "expected_error_codes": ["runnable_claim_without_backend_capability"],
            "inventory": runnable_without_backend_capability,
            "capabilities_override": unavailable_docker_capabilities,
        },
    ]


capabilities = collect_capabilities()
inventory = build_inventory(capabilities)
write_json(capabilities_path, capabilities)
write_json(inventory_path, inventory)
write_json(selectors_path, inventory["selectors"])

validator = Validator(capabilities)
valid_result = validator.validate(inventory)

negative_fixtures = build_negative_fixtures(inventory, capabilities)
negative_results = []
for fixture in negative_fixtures:
    fixture_validator = Validator(fixture.get("capabilities_override", capabilities))
    result = fixture_validator.validate(fixture["inventory"])
    observed_codes = sorted({error["code"] for error in result["errors"]})
    expected_codes = sorted(fixture["expected_error_codes"])
    expected_present = all(code in observed_codes for code in expected_codes)
    rejected = bool(result["errors"])
    negative_results.append(
        {
            "name": fixture["name"],
            "status": "passed" if rejected and expected_present else "failed",
            "expected_error_codes": expected_codes,
            "observed_error_codes": observed_codes,
            "errors": result["errors"],
        }
    )
write_json(negative_fixtures_path, negative_fixtures)

capability_summary = {
    backend: {
        "available": status["available"],
        "reasons": status["reasons"],
        "evidence_refs": status["evidence_refs"],
    }
    for backend, status in capabilities["backends"].items()
}

required_backends = {
    "docker",
    "incus",
    "qemu-vm",
    "macos-ssh-host",
    "windows-ssh-host",
    "windows-winrm-host",
}
inventory_backends = {guest["backend"] for guest in inventory["guests"]}
base_schemes = set()
for guest in inventory["guests"]:
    base_id = guest["base_artifact_id"]
    if base_id.startswith("docker-image:"):
        base_schemes.add("docker-image")
    elif base_id.startswith("incus-image:"):
        base_schemes.add("incus-image")
    elif base_id.startswith("incus-snapshot:"):
        base_schemes.add("incus-snapshot")
    elif base_id.startswith("vm-snapshot:"):
        base_schemes.add("vm-snapshot")
    elif base_id.startswith("host-profile:macos/"):
        base_schemes.add("host-profile:macos")
    elif base_id.startswith("host-profile:windows/"):
        base_schemes.add("host-profile:windows")

negative_by_name = {result["name"]: result for result in negative_results}
assertions = {
    "unique_evidence_dir": evidence_dir.name == run_id and evidence_dir.is_dir(),
    "host_capabilities_probed": all(
        key in capabilities["commands"]
        for key in [
            "docker_version",
            "docker_info",
            "incus_version",
            "qemu_version",
            "ssh_version",
        ]
    )
    and bool(capabilities["backend_probe_selection"]["incus"]["attempted_command_keys"])
    and "/dev/kvm" in capabilities["devices"],
    "incus_available_uses_successful_daemon_probe": (
        not capabilities["backends"]["incus"]["available"]
        or (
            capabilities["backend_probe_selection"]["incus"]["success"] is True
            and capabilities["backend_probe_selection"]["incus"]["stdout_log"]
            in capabilities["backends"]["incus"]["evidence_refs"]
            and (evidence_dir / capabilities["backend_probe_selection"]["incus"]["stdout_log"]).exists()
        )
    ),
    "unavailable_backends_recorded_with_reasons": all(
        status["available"] or bool(status["reasons"])
        for status in capabilities["backends"].values()
    ),
    "inventory_covers_required_backends": required_backends <= inventory_backends,
    "base_artifact_schemes_validated": {
        "docker-image",
        "incus-image",
        "incus-snapshot",
        "vm-snapshot",
        "host-profile:macos",
        "host-profile:windows",
    }
    <= base_schemes,
    "selectors_are_exact_match": all(
        item["status"] == "passed" for item in valid_result["selector_results"]
    ),
    "quarantined_records_excluded": any(
        item["name"] == "incus_rpm_quarantine_excludes"
        and item["matched_guest_ids"] == []
        and item["status"] == "passed"
        for item in valid_result["selector_results"]
    ),
    "duplicate_mutable_records_with_same_labels_have_distinct_ids": all(
        error["code"] != "duplicate_mutable_resource" for error in valid_result["errors"]
    ),
    "malformed_records_fail_closed": all(
        result["status"] == "passed" for result in negative_results
    ),
    "duplicate_mutable_resources_are_rejected": all(
        negative_by_name[name]["status"] == "passed"
        for name in [
            "duplicate_mutable_resource",
            "duplicate_mutable_resource_across_selectors",
        ]
    ),
    "runnable_claims_have_host_evidence": all(
        not error["code"].startswith("runnable_claim")
        for error in valid_result["errors"]
    )
    and negative_by_name["runnable_claim_without_evidence"]["status"] == "passed",
    "runnable_claims_require_backend_capability": negative_by_name[
        "runnable_claim_without_backend_capability"
    ]["status"]
    == "passed",
    "does_not_run_restores_or_package_upgrades": True,
}

failures = []
if valid_result["errors"]:
    failures.append("valid inventory failed validation")
for key, value in assertions.items():
    if value is not True:
        failures.append(f"assertion {key} failed: {value!r}")
for result in negative_results:
    if result["status"] != "passed":
        failures.append(f"negative fixture {result['name']} did not fail closed")

with validator_log_path.open("w", encoding="utf-8") as f:
    f.write("valid_inventory_errors=\n")
    f.write(json.dumps(valid_result["errors"], indent=2, sort_keys=True))
    f.write("\nnegative_fixture_results=\n")
    f.write(json.dumps(negative_results, indent=2, sort_keys=True))
    f.write("\n")

summary = {
    "test_name": "prepared_guest_capability_inventory_contract_detects_backends_and_validates_pool",
    "status": "passed" if not failures else "failed",
    "run_id": run_id,
    "generated_at": now(),
    "evidence_dir": str(evidence_dir),
    "capability_summary": capability_summary,
    "inventory_record_count": len(inventory["guests"]),
    "selector_results": valid_result["selector_results"],
    "record_statuses": valid_result["record_statuses"],
    "negative_fixtures": negative_results,
    "assertions": assertions,
    "limits": [
        "does not run Incus restores",
        "does not run VM restores",
        "does not run macOS package upgrades",
        "does not run Windows package upgrades",
        "does not run full M6 release gates",
    ],
    "failures": failures,
}
write_json(summary_path, summary)

if failures:
    for failure in failures:
        log(f"failure: {failure}")
    raise SystemExit(1)

log("prepared guest capability inventory contract passed")
PY

trap - EXIT
printf 'prepared_guest_capabilities passed\n'
printf 'evidence: %s\n' "$EVIDENCE_DIR"
