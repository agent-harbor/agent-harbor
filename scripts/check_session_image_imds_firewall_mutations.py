#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Prove scripts/check_session_image_imds_firewall.py by mutation.

Each entry below is an edit the contract exists to reject: one line that reads
as harmless and leaves a session image without the IMDS firewall, or lets a
session start without it. The first is the defect the contract was written
for: the firewall unit's `ConditionPathExists=/usr/bin/iptables`, false on
Ubuntu (whose iptables is in /usr/sbin), which skipped the unit silently.

The harness copies the files the contract reads into a scratch tree, applies
one mutation, and requires the contract to fail on exactly that tree; the
unmutated copy must pass first, so a rejection is attributable to the mutation
and not to the copy.

Usage:
  python3 -I scripts/check_session_image_imds_firewall_mutations.py [--only NAME] [--log FILE]

The log names each mutation and every check that rejected it. On success the
harness prints one line (and deletes the log unless --log was given); on
failure it prints the mutation the contract accepted and the log's path and
size.
"""

from __future__ import annotations

import argparse
import importlib.util
import os
from pathlib import Path
import shutil
import sys
import tempfile
from types import ModuleType


def load_contract() -> ModuleType:
    """The contract module, by path: no directory is added to sys.path."""
    path = Path(__file__).resolve().parent / "check_session_image_imds_firewall.py"
    spec = importlib.util.spec_from_file_location("check_session_image_imds_firewall", path)
    if spec is None or spec.loader is None:
        raise SystemExit(f"cannot load the contract from {path}")
    module = importlib.util.module_from_spec(spec)
    # Registered before it runs: its dataclasses look their module up here.
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


contract = load_contract()

SCRIPT = contract.SCRIPT
UNIT = contract.UNIT
INSTALLER = contract.INSTALLER
AGENT_UNIT = contract.AGENT_UNIT
DOCKERFILE = contract.DOCKERFILE
PACKER = contract.PACKER
NSP10 = contract.NSP10
PLAIN_BASE = contract.PLAIN_BASE
NIX_RUST_SOURCES = contract.NIX_RUST_SOURCES
NIXOS_BASE = contract.NIXOS_BASE
NIXOS_MODULE = contract.NIXOS_MODULE

# Everything the contract reads, relative to the repository root.
FIXTURE_FILES = (
    SCRIPT,
    UNIT,
    INSTALLER,
    AGENT_UNIT,
    DOCKERFILE,
    PACKER,
    NSP10,
    PLAIN_BASE,
    NIX_RUST_SOURCES,
    NIXOS_BASE,
    NIXOS_MODULE,
)

VERIFY = "/usr/local/lib/agent-harbor/install-imds-firewall.sh --verify"

# name -> (file, old, new). `old` must occur exactly once in the file.
MUTATIONS: dict[str, tuple[str, str, str]] = {
    # -- the defect: a condition on a fixed path skips the guard silently --
    "unit-condition-on-a-fixed-iptables-path": (
        UNIT,
        "DefaultDependencies=no\n",
        "DefaultDependencies=no\nConditionPathExists=/usr/bin/iptables\n",
    ),
    "unit-not-started-at-boot": (UNIT, "WantedBy=sysinit.target\n", ""),
    # -- the script: command lookup, root exempt, a readiness mode --
    "script-names-iptables-by-path": (
        SCRIPT,
        'IPTABLES="$(command -v iptables || true)"',
        'IPTABLES="/usr/bin/iptables"',
    ),
    "script-looks-up-in-the-callers-path": (
        SCRIPT,
        "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/run/current-system/sw/bin\n",
        'PATH="$PATH:/usr/sbin"\n',
    ),
    "script-does-not-exempt-root": (SCRIPT, "  EXEMPT_UIDS=(0)\n", "  EXEMPT_UIDS=()\n"),
    "script-exempts-the-session-account": (
        SCRIPT,
        'EXEMPT_USERS=("ah-enroll" "spire-agent")',
        'EXEMPT_USERS=("ah-enroll" "spire-agent" "agent")',
    ),
    "script-has-no-readiness-mode": (SCRIPT, "  --verify)\n", "  --is-active)\n"),
    # -- every image installs the script and the unit --
    "installer-does-not-install-the-script": (
        INSTALLER,
        'install -D -m 0755 "$UNIT_DIR/install-imds-firewall.sh" /usr/local/lib/agent-harbor/install-imds-firewall.sh\n',
        "",
    ),
    "installer-does-not-enable-the-unit": (
        INSTALLER,
        "units=(ah-imds-firewall.service ah-server-enrollment-agent.service",
        "units=(ah-server-enrollment-agent.service",
    ),
    "oci-image-does-not-copy-the-firewall": (
        DOCKERFILE,
        "     install-imds-firewall.sh \\\n     ah-imds-firewall.service \\\n",
        "",
    ),
    "oci-image-has-no-firewall-tool": (DOCKERFILE, "        iptables \\\n", ""),
    "aws-ami-does-not-upload-the-firewall": (
        PACKER,
        '      "${local.session_services_dir}/install-imds-firewall.sh",\n'
        '      "${local.session_services_dir}/ah-imds-firewall.service",\n',
        "",
    ),
    "nsp10-vm-does-not-stage-the-firewall": (
        NSP10,
        ' "$SERVICES_DIR/install-imds-firewall.sh" \\\n    "$SERVICES_DIR/ah-imds-firewall.service" "$STAGE/"\n',
        ' "$STAGE/"\n',
    ),
    "plain-base-guest-does-not-write-the-script": (
        PLAIN_BASE,
        '    ProvisioningFile {\n        name: "install-imds-firewall.sh",\n',
        '    ProvisioningFile {\n        name: "install-imds-firewall.bash",\n',
    ),
    "nix-source-filter-drops-the-script": (
        NIX_RUST_SOURCES,
        "        ../packaging/sc27-base-images/ubuntu/install-imds-firewall.sh\n",
        "",
    ),
    # -- the session's readiness: the agent waits on the guard --
    "agent-only-wants-the-guard": (
        AGENT_UNIT,
        "BindsTo=ah-imds-firewall.service\n",
        "Wants=ah-imds-firewall.service\n",
    ),
    "agent-not-ordered-after-the-guard": (
        AGENT_UNIT,
        "After=network.target ah-imds-firewall.service\n",
        "After=network.target\n",
    ),
    "agent-ignores-a-failed-check": (
        AGENT_UNIT,
        f"ExecStartPre=+/bin/bash {VERIFY}\n",
        f"ExecStartPre=-+/bin/bash {VERIFY}\n",
    ),
    "agent-checks-without-root": (
        AGENT_UNIT,
        f"ExecStartPre=+/bin/bash {VERIFY}\n",
        f"ExecStartPre=/bin/bash {VERIFY}\n",
    ),
    "agent-runs-the-check-through-its-path": (
        AGENT_UNIT,
        f"ExecStartPre=+/bin/bash {VERIFY}\n",
        f"ExecStartPre=+{VERIFY}\n",
    ),
    "agent-has-no-readiness-check": (AGENT_UNIT, f"ExecStartPre=+/bin/bash {VERIFY}\n", ""),
    # -- the NixOS image --
    "nixos-image-does-not-import-the-guard": (NIXOS_BASE, "    ./nixos-modules/ah-imds-firewall.nix\n", ""),
    "nixos-image-disables-the-guard": (
        NIXOS_BASE,
        "services.agent-harbor.imds-firewall.enable = true;",
        "services.agent-harbor.imds-firewall.enable = false;",
    ),
    "nixos-guard-skipped-without-net-admin": (
        NIXOS_MODULE,
        "      unitConfig.DefaultDependencies = false;\n",
        '      unitConfig.DefaultDependencies = false;\n      unitConfig.ConditionCapability = "CAP_NET_ADMIN";\n',
    ),
    "nixos-tool-not-in-the-system-profile": (
        NIXOS_MODULE,
        "    environment.systemPackages = [ config.networking.firewall.package ];\n",
        "",
    ),
    "nixos-daemon-only-wants-the-guard": (
        NIXOS_MODULE,
        "systemd.services.ah-enrollment-daemon.bindsTo = [",
        "systemd.services.ah-enrollment-daemon.wants = [",
    ),
    "nixos-daemon-has-no-readiness-check": (
        NIXOS_MODULE,
        "/bin/install-imds-firewall.sh --verify",
        "/bin/install-imds-firewall.sh",
    ),
}


def copy_fixture(root: Path, into: Path) -> None:
    for relative in FIXTURE_FILES:
        source = root / relative
        target = into / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)


def mutate(tree: Path, name: str) -> None:
    relative, old, new = MUTATIONS[name]
    path = tree / relative
    text = path.read_text(encoding="utf-8")
    if text.count(old) != 1:
        raise RuntimeError(
            f"{name}: expected one occurrence of {old!r} in {relative}, found {text.count(old)}; "
            "update the mutation to the file's current text"
        )
    path.write_text(text.replace(old, new, 1), encoding="utf-8")


def failures_of(tree: Path) -> list[str]:
    report = contract.Report()
    contract.check(tree, report)
    return list(report.failures)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=contract.DEFAULT_ROOT, help="repository root whose files are mutated")
    parser.add_argument("--only", action="append", default=[], help="run only this mutation (repeatable)")
    parser.add_argument("--log", type=Path, help="log file (default: a new file in the temporary directory)")
    args = parser.parse_args(argv)
    unknown = set(args.only) - set(MUTATIONS)
    if unknown:
        parser.error(f"unknown mutation(s): {sorted(unknown)}")
    names = args.only or list(MUTATIONS)
    root = args.root.resolve()

    if args.log:
        log_path = args.log
    else:
        fd, name = tempfile.mkstemp(prefix="check-session-image-imds-firewall-mutations.", suffix=".log")
        os.close(fd)
        log_path = Path(name)
    lines: list[str] = []
    accepted: list[str] = []
    scratch = Path(tempfile.mkdtemp(prefix="imds-firewall-mutations."))
    try:
        pristine = scratch / "pristine"
        copy_fixture(root, pristine)
        failures = failures_of(pristine)
        lines.append(f"pristine copy: {len(failures)} failure(s)")
        lines.extend(f"  {failure}" for failure in failures)
        if failures:
            accepted.append("(the unmutated copy fails, so no rejection below would mean anything)")
        else:
            for name in names:
                tree = scratch / name
                copy_fixture(root, tree)
                mutate(tree, name)
                failures = failures_of(tree)
                lines.append(f"{'rejected' if failures else 'ACCEPTED'} {name} ({MUTATIONS[name][0]})")
                lines.extend(f"  {failure}" for failure in failures)
                if not failures:
                    accepted.append(name)
                shutil.rmtree(tree, ignore_errors=True)
    finally:
        if "AH_KEEP_MUTATION_TREES" not in os.environ:
            shutil.rmtree(scratch, ignore_errors=True)
        log_path.write_text("\n".join(lines) + "\n", encoding="utf-8")

    if accepted:
        for name in accepted:
            print(f"the contract accepted the mutation {name}", file=sys.stderr)
        print(f"log: {log_path} ({log_path.stat().st_size} bytes)", file=sys.stderr)
        return 1
    print(f"session image IMDS firewall: {len(names)} mutation(s) rejected, the unmutated copy accepted")
    if not args.log:
        log_path.unlink()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
