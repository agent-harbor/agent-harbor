#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Run repeatable transparent fault probes across agents and HTTP statuses."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import probe_agent_credential_reload as reload_probe


DEFAULT_FAULT_STATUSES = (429, 500, 505)

AGENT_INFERENCE_PATHS = {
    "grok": ["/v1/responses", "/v1/chat/completions"],
}


def tail(value: str, limit: int = 4000) -> str:
    if len(value) <= limit:
        return value
    return value[-limit:]


def parse_probe_json(stdout: str) -> dict[str, Any] | None:
    try:
        value = json.loads(stdout)
    except json.JSONDecodeError:
        return None
    return value if isinstance(value, dict) else None


def summarize_probe(
    *,
    agent: str,
    fault_profile: str,
    fault_status: int | None,
    completed: subprocess.CompletedProcess[str],
) -> dict[str, Any]:
    result = parse_probe_json(completed.stdout)
    if result is None:
        return {
            "agent": agent,
            "fault_profile": fault_profile,
            "fault_status": fault_status,
            "probe_exit_code": completed.returncode,
            "captured_backend_attempts": 0,
            "client_inference_retry_detected": False,
            "classification": "probe-failed",
            "stdout_tail": tail(completed.stdout),
            "stderr_tail": tail(completed.stderr),
        }

    attempts = result.get("attempts", [])
    if not isinstance(attempts, list):
        attempts = []

    return {
        "agent": agent,
        "auth_scenario": result.get("auth_scenario"),
        "billing_model": result.get("billing_model"),
        "subscription_protocol": result.get("subscription_protocol"),
        "fault_profile": result.get("fault_profile", fault_profile),
        "fault_status": result.get("fault_status", fault_status),
        "probe_exit_code": completed.returncode,
        "child_exit_code": result.get("child_exit_code"),
        "timed_out": result.get("timed_out"),
        "captured_backend_attempts": len(attempts),
        "fault_attempt": result.get("credential_switched_at_attempt"),
        "client_inference_retry_detected": result.get(
            "client_inference_retry_detected", False
        ),
        "inference_attempts_after_fault": result.get("inference_attempts_after_fault", 0),
        "dynamic_reload_detected": result.get("dynamic_reload_detected", False),
        "primary_reused_after_switch": result.get("primary_reused_after_switch", False),
        "first_retry_auth_label": result.get("first_retry_auth_label"),
        "first_alternate_attempt": result.get("first_alternate_attempt"),
        "classification": result.get("classification"),
        "work_dir": result.get("work_dir"),
        "mitm_out_dir": result.get("mitm_out_dir"),
        "stdout_tail": result.get("stdout_tail"),
        "stderr_tail": result.get("stderr_tail"),
    }


def run_single_probe(
    *,
    probe_path: Path,
    agent: str,
    fault_profile: str,
    fault_status: int | None,
    timeout: float,
    child_cwd: str,
    extra_args: list[str],
) -> dict[str, Any]:
    command = [
        sys.executable,
        str(probe_path),
        agent,
        "--timeout",
        str(timeout),
        "--fault-profile",
        fault_profile,
        "--cwd",
        child_cwd,
        *extra_args,
    ]
    if fault_status is not None:
        command.extend(["--fault-status", str(fault_status)])
    completed = subprocess.run(
        command,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    return summarize_probe(
        agent=agent,
        fault_profile=fault_profile,
        fault_status=fault_status,
        completed=completed,
    )


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--agent",
        action="append",
        choices=reload_probe.ALL_PROBE_AGENTS,
        help=(
            "Agent to run. May be repeated. Defaults to every active "
            "credential-reload probe target."
        ),
    )
    parser.add_argument(
        "--fault-status",
        action="append",
        type=int,
        help=(
            "HTTP status to inject. May be repeated. Defaults to 429, 500, 505 "
            "for the generic profile, or the profile default for named profiles."
        ),
    )
    parser.add_argument(
        "--fault-profile",
        action="append",
        choices=reload_probe.FAULT_PROFILES,
        help=(
            "Named fault body/header profile. May be repeated. Defaults to generic."
        ),
    )
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument(
        "--child-cwd",
        default=os.getcwd(),
        help="Working directory passed to each child agent probe.",
    )
    parser.add_argument(
        "--probe",
        type=Path,
        default=Path(__file__).with_name("probe_agent_credential_reload.py"),
        help="Path to the credential reload probe script.",
    )
    parser.add_argument(
        "--extra-probe-arg",
        action="append",
        default=[],
        help="Additional raw argument passed to every credential reload probe.",
    )
    parser.add_argument(
        "--output",
        type=Path,
        help="Optional path where the JSON summary should be written.",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    agents = args.agent or list(reload_probe.ACTIVE_PROBE_AGENTS)
    fault_profiles = args.fault_profile or ["generic"]
    explicit_statuses = args.fault_status is not None
    fault_statuses = args.fault_status or (
        list(DEFAULT_FAULT_STATUSES) if fault_profiles == ["generic"] else [None]
    )
    status_source = (
        "explicit"
        if explicit_statuses
        else "generic-default"
        if fault_statuses != [None]
        else "profile-default"
    )
    rows = [
        run_single_probe(
            probe_path=args.probe,
            agent=agent,
            fault_profile=fault_profile,
            fault_status=fault_status,
            timeout=args.timeout,
            child_cwd=args.child_cwd,
            extra_args=args.extra_probe_arg,
        )
        for agent in agents
        for fault_profile in fault_profiles
        for fault_status in fault_statuses
    ]

    output = {
        "agents": agents,
        "inference_paths": {
            agent: AGENT_INFERENCE_PATHS.get(agent, []) for agent in agents
        },
        "fault_profiles": fault_profiles,
        "fault_statuses": (
            fault_statuses if status_source != "profile-default" else "profile-default"
        ),
        "fault_status_source": status_source,
        "results": rows,
    }
    if args.output is not None:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(output, indent=2) + "\n")
    print(json.dumps(output, indent=2))
    return 1 if any(row["probe_exit_code"] != 0 for row in rows) else 0


if __name__ == "__main__":
    raise SystemExit(main())
