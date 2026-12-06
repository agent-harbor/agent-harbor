#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""AWP3: the doctor's simulator requests, evaluated against the reference
module's policies by an evaluator independent of the doctor.

`ah cloud aws doctor` asks the IAM policy simulator a fixed list of requests
(crates/ah-cloud-vm/src/aws_doctor_probes.json) and compares each decision
with the one the contract requires. Its tests answer from recordings. This
check closes the loop the recordings leave open: it evaluates the same list,
read here with Python's json module (none of the doctor's Rust code, none of
its response parsing), against the reference module's policies as Terraform
renders them, with principalmapper's local evaluator, through the AWP4
harness (contrib/terraform/aws-session-provisioning/tests: harness.py,
iam_model.py; read-only). Every request must get the decision the list
requires; so the list, the reference policies and the conforming account the
doctor's tests record cannot drift apart.

The module is planned with the host's default allowlists (region us-east-1,
types t3.small and t3.medium, which are also the module's defaults), no guest
profile and key self-rotation off (the AWP4 minimal plan).

Mocks (allowed_mocks): Moto answers the plan's reads and principalmapper
stands in for the IAM policy simulator, as in AWP4 (no AWS account may be
touched before the proof run, AWC-AREQ10).

Vacuity guard: the list holds allowed requests (asserted allowed) and denied
ones (asserted denied), and every expanded request is evaluated.

Falsifying mutation (by hand, recorded in the milestone): a copy of the
module (AH_DOCTOR_REFERENCE_MODULE) whose provisioner may call
iam:CreateRole turns the `iam-create-role` request red.

Usage: crates/ah-cloud-vm/tests/aws_doctor_reference_policies.sh
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
TESTS = REPO / "contrib/terraform/aws-session-provisioning/tests"
PROBES = REPO / "crates/ah-cloud-vm/src/aws_doctor_probes.json"
sys.path.insert(0, str(TESTS))

import harness  # noqa: E402
import iam_model as im  # noqa: E402
import test_module_policies as amp  # noqa: E402

ALLOWED_REGIONS = ["us-east-1"]
ALLOWED_TYPES = ["t3.small", "t3.medium"]
ARGS = {**amp.MODULE_ARGS_MINIMAL, "regions": ALLOWED_REGIONS}


def expand(probe_file: dict, values: dict[str, str]) -> list[dict]:
    """The probes with their placeholders filled, each `expand`ed probe
    repeated for every candidate outside the allowlists."""
    out = []
    for spec in probe_file["probes"]:
        kind = spec.get("expand")
        if kind is None:
            variants = [{}]
        elif kind == "other_region":
            variants = [{"other_region": r} for r in probe_file["other_regions"] if r not in ALLOWED_REGIONS]
        elif kind == "unbounded_type":
            variants = [{"unbounded_type": t} for t in probe_file["unbounded_instance_types"] if t not in ALLOWED_TYPES]
        else:
            raise SystemExit(f"unknown expand {kind!r}")
        for extra in variants:
            subst = {**values, **extra}

            def fill(text: str) -> str:
                for key, value in subst.items():
                    text = text.replace("{" + key + "}", value)
                return text

            context = {}
            for key, value in spec["context"].items():
                context[fill(key)] = [fill(v) for v in value] if isinstance(value, list) else fill(value)
            out.append({
                "id": spec["id"] + (":" + next(iter(extra.values())) if extra else ""),
                "action": fill(spec["action"]),
                "resource": fill(spec["resource"]),
                "context": context,
                "allowed": spec["expect"] == "allowed",
            })
    return out


def main() -> int:
    tools = harness.Tools(sys.argv[1] if len(sys.argv) > 1 else None)
    override = os.environ.get("AH_DOCTOR_REFERENCE_MODULE")
    if override:
        harness.MODULE = Path(override)
    parent = Path(tempfile.mkdtemp(prefix="aws-doctor-reference-"))
    log = harness.Log(parent / "aws_doctor_reference_policies.log")
    log.write(f"module: {harness.MODULE}")
    problems: list[str] = []
    try:
        model = amp.plan_model(tools, log, parent, ARGS)
        provisioner = model.principal(amp.PROVISIONER)
        node = im.node(model, amp.PROVISIONER)
        probes = expand(
            json.loads(PROBES.read_text()),
            {
                "account": amp.ACCOUNT,
                "region": ALLOWED_REGIONS[0],
                "prefix": amp.P,
                "role_arn": provisioner.arn,
                "allowed_type": ALLOWED_TYPES[0],
                "deadline": "2030-01-01T00:00:00Z",
            },
        )
        allowed = sum(1 for p in probes if p["allowed"])
        if allowed < 2 or len(probes) - allowed < 10:
            problems.append(f"vacuity guard: {allowed} allowed and {len(probes) - allowed} denied requests")
        for p in probes:
            got = im.authorized(node, p["action"], [(p["resource"], p["context"])], region=ALLOWED_REGIONS[0])
            ok = got == p["allowed"]
            log.write(f"{'ok  ' if ok else 'FAIL'} {p['id']}: {p['action']} on {p['resource']} -> "
                      f"{'allowed' if got else 'denied'} (required {'allowed' if p['allowed'] else 'denied'})")
            if not ok:
                problems.append(f"{p['id']}: the reference policies {'allow' if got else 'deny'} it")
        log.write(f"{len(probes)} requests evaluated, {allowed} required allowed")
    except Exception as exc:  # noqa: BLE001 - reported with the log
        import traceback

        problems.append(f"error: {exc!r}")
        log.write(traceback.format_exc())
    if problems:
        print(f"aws_doctor_reference_policies: FAILED ({len(problems)})")
        for p in problems[:40]:
            print(f"  - {p}")
        print(f"  log: {log.describe()}")
        return 1
    print(f"aws_doctor_reference_policies: passed ({len(probes)} requests; log: {log.path})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
