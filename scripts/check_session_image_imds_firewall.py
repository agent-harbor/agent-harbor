#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Every session image definition really applies the IMDS firewall.

The IMDS leak guard (specs/Cloud-VM-Bootstrap-Wire.md §6) is a script,
install-imds-firewall.sh, run at boot by ah-imds-firewall.service. It only
protects a session if four things hold in every image a session runs in, and
this contract checks each of them from the image definitions' text, without
building an image or touching the host firewall:

  installed   the image definition puts the script and its unit into the
              image: the shared Ubuntu installer (install-ah-session-services.sh)
              installs and enables them, and every Ubuntu image definition (the
              AWS AMI's Packer template, the OCI Dockerfile, the NSP10 local VM)
              hands it both files; the NixOS image imports the NixOS module
              that runs the same script.
  lookup      the firewall tool is found by command lookup (`command -v`), never
              at a fixed path. A fixed path is how the guard came to be skipped
              on Ubuntu: the unit's `ConditionPathExists=/usr/bin/iptables` is
              false where iptables lives in /usr/sbin, and a failed condition
              skips a unit silently. So no Condition*=/Assert*= in the unit, no
              fixed tool path in the script, and the lookup searches a fixed
              list of system directories, never the caller's PATH (the
              readiness check runs as root inside a unit whose PATH has an
              agent-writable directory).
  root        root is exempt (cloud-init reads the instance metadata as root;
              root can remove the guard anyway) and everything else falls
              through to an unconditional REJECT, the session's `agent`
              account included. Checked on the rules the script itself plans
              (`--check-syntax`, for both the iptables and the nft backend).
  readiness   a session cannot start while the guard is not active: the
              enrollment agent, which starts every session, is bound to the
              firewall unit (BindsTo=/Requires= plus After=) and runs the
              script's `--verify` as root before it starts (ExecStartPre=+, not
              ignorable), in the Ubuntu unit and in the NixOS image.

An inventory check keeps the list honest: a new file that runs the Ubuntu
installer, or a new NixOS configuration that turns the enrollment agent on
without the base image, fails the contract until it is covered here.

Usage:
  python3 -I scripts/check_session_image_imds_firewall.py [--root DIR] [--log FILE]

Prints one line on success. On failure it prints each failed check and the
path and size of a log holding the full detail (the plans the script printed,
every file read). scripts/check_session_image_imds_firewall_mutations.py proves
the checks by mutation.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

DEFAULT_ROOT = Path(__file__).resolve().parents[1]

# The shared Ubuntu provisioning directory: the Docker build context of the OCI
# image, and the directory the Packer template and the NSP10 test upload from.
SERVICES_DIR = "packaging/sc27-base-images/ubuntu"
SCRIPT = f"{SERVICES_DIR}/install-imds-firewall.sh"
UNIT = f"{SERVICES_DIR}/ah-imds-firewall.service"
# The script's and the unit's earlier homes. They may stay as links to the
# copies above, but never as a second, different copy.
LEGACY_SCRIPT = "scripts/install-imds-firewall.sh"
LEGACY_UNIT = "packaging/systemd/ah-imds-firewall.service"

INSTALLER = f"{SERVICES_DIR}/install-ah-session-services.sh"
AGENT_UNIT = f"{SERVICES_DIR}/ah-server-enrollment-agent.service"
DOCKERFILE = f"{SERVICES_DIR}/Dockerfile"
PACKER = "infra/packer/aws-session-base.pkr.hcl"
NSP10 = "tests/nsp10-session-guest/run.sh"
NIXOS_BASE = "nix/ah-linux-nixos-base.nix"
NIXOS_MODULE = "nix/nixos-modules/ah-imds-firewall.nix"
# The launcher's runtime twin of the Ubuntu image: it turns a plain cloud
# instance into a session guest with the same files, compiled in.
PLAIN_BASE = "crates/ah-named-starting-points/src/session_guest.rs"
# The Nix build's source filter must select every file PLAIN_BASE compiles in.
NIX_RUST_SOURCES = "nix/packages.nix"

UNIT_NAME = "ah-imds-firewall.service"
INSTALLED_SCRIPT = "/usr/local/lib/agent-harbor/install-imds-firewall.sh"
FIREWALL_FILES = ("install-imds-firewall.sh", "ah-imds-firewall.service")
INSTALLER_NAME = "install-ah-session-services.sh"
# The session's account (UID 605 in every image); it must never be exempt.
SESSION_USER = "agent"
CHAIN = "AH_IMDS_GUARD"

# Every Ubuntu image definition: each hands the installer the firewall's files
# in its own way (Packer upload, Docker COPY, NSP10 staging, compiled-in).
UBUNTU_DEFINITIONS = (PACKER, DOCKERFILE, NSP10, PLAIN_BASE)
# Files that may mention the Ubuntu installer without being an image
# definition: the installer itself, the Nix source filter (checked below) and
# this contract with its mutations.
INSTALLER_MENTIONS_ALLOWED = {
    INSTALLER,
    NIX_RUST_SOURCES,
    "scripts/check_session_image_imds_firewall.py",
    "scripts/check_session_image_imds_firewall_mutations.py",
}
# Prose mentions do not define an image.
PROSE_SUFFIXES = (".md", ".org", ".txt", ".rst", ".adoc")
# NixOS files that may run the enrollment agent: the image itself, the module
# that defines the agent's unit, and the firewall module.
NIX_SESSION_DEFINITIONS = {NIXOS_BASE, "nix/nixos-modules/ah-enrollment-daemon.nix", NIXOS_MODULE}
# Module evaluation tests and the local test harnesses (the SC15 Incus roles,
# the test-suite VM) boot no cloud instance, so no metadata service to guard.
NIX_TEST_PREFIXES = ("tests/", "nix-shell-tests/", "nix/nixos-modules/tests/", "nix/vm-recipes/")

FIXED_TOOL_PATH = re.compile(
    r"(?<![\w.-])(?:/usr)?(?:/local)?/s?bin/"
    r"(?:iptables|ip6tables|nft|iptables-legacy|ip6tables-legacy|iptables-nft|ip6tables-nft|xtables-[\w-]+)\b"
)


@dataclass
class Report:
    """Failed checks, and a log of everything read and run."""

    failures: list[str] = field(default_factory=list)
    lines: list[str] = field(default_factory=list)

    def fail(self, check: str, message: str) -> None:
        self.failures.append(f"[{check}] {message}")
        self.lines.append(f"FAIL [{check}] {message}")

    def log(self, message: str) -> None:
        self.lines.append(message)


class Tree:
    """Read-only access to the repository tree being checked."""

    def __init__(self, root: Path, report: Report) -> None:
        self.root = root
        self.report = report

    def exists(self, relative: str) -> bool:
        return (self.root / relative).is_file()

    def text(self, relative: str) -> str | None:
        path = self.root / relative
        try:
            text = path.read_text(encoding="utf-8")
        except FileNotFoundError:
            return None
        self.report.log(f"read {relative} ({len(text)} bytes)")
        return text


# ---------------------------------------------------------------------------
# Parsers
# ---------------------------------------------------------------------------


def shell_code(text: str) -> str:
    """Shell text without comment-only lines and with continuations joined."""
    kept = [line for line in text.splitlines() if not line.lstrip().startswith("#")]
    return re.sub(r"\\\n", " ", "\n".join(kept))


def parse_unit(text: str) -> dict[str, list[tuple[str, str]]]:
    """A systemd unit file as {section: [(key, value), ...]} (systemd.syntax(7))."""
    sections: dict[str, list[tuple[str, str]]] = {}
    current = ""
    for raw in re.sub(r"\\\n", " ", text).splitlines():
        line = raw.strip()
        if not line or line[0] in "#;":
            continue
        if line.startswith("[") and line.endswith("]"):
            current = line[1:-1]
            sections.setdefault(current, [])
            continue
        key, sep, value = line.partition("=")
        if sep:
            sections.setdefault(current, []).append((key.strip(), value.strip()))
    return sections


def unit_values(unit: dict[str, list[tuple[str, str]]], section: str, key: str) -> list[str]:
    """All values of `key` in `section`, space-separated lists split."""
    values: list[str] = []
    for k, v in unit.get(section, []):
        if k == key:
            values.extend(v.split())
    return values


def unit_entries(unit: dict[str, list[tuple[str, str]]], section: str, key: str) -> list[str]:
    """All values of `key` in `section`, one per directive line (Exec*= keys)."""
    return [v for k, v in unit.get(section, []) if k == key]


def dockerfile_instructions(text: str) -> list[tuple[str, str]]:
    """(INSTRUCTION, arguments) pairs, continuation lines joined."""
    joined = re.sub(r"\\\n", " ", "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#")))
    out = []
    for line in joined.splitlines():
        match = re.match(r"\s*([A-Za-z]+)\s+(.*)$", line)
        if match:
            out.append((match.group(1).upper(), match.group(2)))
    return out


def hcl_blocks(text: str, header: str) -> list[str]:
    """The bodies of every `header { ... }` block (header is a regex)."""
    bodies = []
    for match in re.finditer(header + r"\s*\{", text):
        depth = 0
        for i in range(match.end() - 1, len(text)):
            if text[i] == "{":
                depth += 1
            elif text[i] == "}":
                depth -= 1
                if depth == 0:
                    bodies.append(text[match.end() : i])
                    break
    return bodies


def nix_code(text: str) -> str:
    """Nix text without `#` comments (good enough for the module's shape)."""
    return "\n".join(re.sub(r"(^|\s)#.*$", r"\1", line) for line in text.splitlines())


def nix_attr_list(code: str, path_regex: str) -> str | None:
    """The text inside `<path> = [ ... ];` for an attribute path regex."""
    match = re.search(path_regex + r"\s*=\s*(?:lib\.mk\w+\s*)?\[", code)
    if not match:
        return None
    depth = 0
    for i in range(match.end() - 1, len(code)):
        if code[i] == "[":
            depth += 1
        elif code[i] == "]":
            depth -= 1
            if depth == 0:
                return code[match.end() : i]
    return None


def nix_strings(text: str) -> list[str]:
    """The double-quoted string literals of a Nix fragment (no escapes needed)."""
    return re.findall(r'"((?:[^"\\]|\\.)*)"', text)


# ---------------------------------------------------------------------------
# The firewall script's own plan
# ---------------------------------------------------------------------------


def run_plan(tree: Tree, script: str, *args: str) -> tuple[int, str]:
    """`bash <script> --check-syntax [args]`: the rules it would install."""
    result = subprocess.run(
        ["bash", str(tree.root / script), "--check-syntax", *args],
        capture_output=True,
        text=True,
        timeout=60,
        cwd=tree.root,
        env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LC_ALL": "C"},
    )
    tree.report.log(
        f"$ bash {script} --check-syntax {' '.join(args)}\nexit={result.returncode}\n"
        f"--- stdout\n{result.stdout}--- stderr\n{result.stderr}---"
    )
    return result.returncode, result.stdout


def iptables_chain_rules(plan: str, tool: str) -> list[list[str]]:
    """The rules the iptables plan appends to the guard chain, in order."""
    rules = []
    for line in plan.splitlines():
        tokens = line.split()
        if not tokens or tokens[0] != tool:
            continue
        tokens = [t for t in tokens[1:] if t not in ("-w", "--wait")]
        if tokens[:2] == ["-A", CHAIN]:
            rules.append(tokens[2:])
    return rules


def check_iptables_plan(report: Report, plan: str) -> None:
    for tool, address in (("iptables", "169.254.169.254"), ("ip6tables", "fd00:ec2::254")):
        rules = iptables_chain_rules(plan, tool)
        if not rules:
            report.fail("root", f"the iptables plan has no {tool} rules in {CHAIN}")
            continue
        if rules[0] != ["-m", "owner", "--uid-owner", "0", "-j", "RETURN"]:
            report.fail(
                "root",
                f"{tool}: the first {CHAIN} rule is `{' '.join(rules[0])}`, not root's exemption "
                "`-m owner --uid-owner 0 -j RETURN` (cloud-init reads the metadata as root)",
            )
        last = rules[-1]
        if last[:2] != ["-j", "REJECT"]:
            report.fail("root", f"{tool}: the last {CHAIN} rule is `{' '.join(last)}`, not an unconditional REJECT")
        for rule in rules[:-1]:
            if not re.fullmatch(r"-m owner --uid-owner \d+ -j RETURN", " ".join(rule)):
                report.fail("root", f"{tool}: {CHAIN} rule `{' '.join(rule)}` is neither an exemption nor the REJECT")
        jumps = [
            line for line in plan.splitlines()
            if line.split()[:1] == [tool] and re.search(rf"\s-[AI] OUTPUT\b.*\s-d {re.escape(address)}(/\d+)?\s.*-j {CHAIN}\b", line)
        ]
        if not jumps:
            report.fail("root", f"{tool}: the plan never sends OUTPUT traffic to {address} through {CHAIN}")


def check_nft_plan(report: Report, plan: str) -> None:
    for family, address in (("ip", "169.254.169.254"), ("ip6", "fd00:ec2::254")):
        rules = [
            line.strip() for line in plan.splitlines()
            if re.match(rf"\s*{family} daddr {re.escape(address)}\s", line)
        ]
        if not rules:
            report.fail("root", f"the nft plan has no rule for {family} daddr {address}")
            continue
        if not re.match(rf"{family} daddr \S+ meta skuid 0 return\b", rules[0]):
            report.fail("root", f"nft {family}: the first rule is `{rules[0]}`, not root's exemption `meta skuid 0 return`")
        if not re.match(rf"{family} daddr \S+ reject\b", rules[-1]):
            report.fail("root", f"nft {family}: the last rule is `{rules[-1]}`, not an unconditional reject")
        for rule in rules[:-1]:
            if not re.match(rf"{family} daddr \S+ meta skuid \d+ return\b", rule):
                report.fail("root", f"nft {family}: rule `{rule}` is neither an exemption nor the reject")
    if not re.search(r"hook output\b", plan):
        report.fail("root", "the nft plan's chain does not hook output")


# ---------------------------------------------------------------------------
# Checks
# ---------------------------------------------------------------------------


def pick(tree: Tree, preferred: str, legacy: str, what: str) -> str | None:
    """The file to judge: the services-dir copy, else the legacy one (failing)."""
    if tree.exists(preferred):
        return preferred
    tree.report.fail(
        "installed",
        f"{preferred} is missing: the {what} must sit in {SERVICES_DIR}, the directory every "
        "Ubuntu image definition provisions from (the OCI image's Docker build context)",
    )
    return legacy if tree.exists(legacy) else None


def check_script(tree: Tree, script: str) -> None:
    report = tree.report
    text = tree.text(script) or ""
    code = shell_code(text)

    for line in code.splitlines():
        if FIXED_TOOL_PATH.search(line):
            report.fail("lookup", f"{script} names the firewall tool by a fixed path: `{line.strip()}`")
    for tool in ("iptables", "ip6tables", "nft"):
        if not re.search(rf"command -v {tool}\b", code):
            report.fail("lookup", f"{script} does not look {tool} up with `command -v {tool}`")
    first_lookup = re.search(r"command -v (iptables|ip6tables|nft)\b", code)
    path_reset = re.search(r"^\s*(?:export\s+)?PATH=(\S+)", code, re.M)
    if not path_reset or "$" in path_reset.group(1):
        report.fail(
            "lookup",
            f"{script} does not set PATH to a fixed list of system directories, so its lookup "
            "searches the caller's PATH (the readiness check runs as root under the enrollment "
            "agent's PATH, which has an agent-writable directory)",
        )
    elif first_lookup and path_reset.start() > first_lookup.start():
        report.fail("lookup", f"{script} looks the firewall tool up before it resets PATH")

    for users in re.findall(r"^\s*\w*USERS=\(([^)]*)\)", code, re.M):
        names = [u.strip("'\"") for u in users.split()]
        if SESSION_USER in names:
            report.fail("root", f"{script} exempts the session account `{SESSION_USER}`")

    if not re.search(r"^\s*--verify\)", code, re.M):
        report.fail("readiness", f"{script} has no --verify mode for the session's readiness check")

    status, plan = run_plan(tree, script)
    if status != 2:
        report.fail("root", f"`{script} --check-syntax` exited {status}, not 2")
    check_iptables_plan(report, plan)
    status, plan = run_plan(tree, script, "--backend", "nft")
    if status != 2:
        report.fail("root", f"`{script} --check-syntax --backend nft` exited {status}, not 2: no nft plan")
    else:
        check_nft_plan(report, plan)


def check_firewall_unit(tree: Tree, unit_path: str) -> None:
    report = tree.report
    unit = parse_unit(tree.text(unit_path) or "")
    for section, entries in unit.items():
        for key, value in entries:
            if key.startswith(("Condition", "Assert")):
                report.fail(
                    "lookup",
                    f"{unit_path} has {key}={value}: a failed condition skips the unit silently, so "
                    "the session starts without the guard",
                )
            if FIXED_TOOL_PATH.search(value):
                report.fail("lookup", f"{unit_path} names the firewall tool by a fixed path: {key}={value}")
    exec_start = unit_entries(unit, "Service", "ExecStart")
    if not any(INSTALLED_SCRIPT in entry.split() for entry in exec_start):
        report.fail("installed", f"{unit_path} does not run {INSTALLED_SCRIPT} (ExecStart={exec_start})")
    if not unit_values(unit, "Install", "WantedBy"):
        report.fail("installed", f"{unit_path} has no WantedBy=, so enabling it starts nothing at boot")


def check_readiness_exec(report: Report, where: str, entries: list[str]) -> None:
    """One ExecStartPre= entry runs `<bash> <script> --verify` as root and may not fail."""
    for entry in entries:
        match = re.match(r"([-+@:!|]*)(\S+)\s+(.*)$", entry.strip())
        if not match:
            continue
        prefix, program, rest = match.groups()
        args = rest.split()
        if "--verify" not in args or not any(a.endswith("install-imds-firewall.sh") for a in args + [program]):
            continue
        if "-" in prefix:
            report.fail("readiness", f"{where}: `{entry}` ignores the check's failure (the `-` prefix)")
        if "+" not in prefix:
            report.fail("readiness", f"{where}: `{entry}` does not run as root (`+` prefix): iptables needs it")
        if not re.fullmatch(r"(/usr)?/bin/bash|/nix/store/[^/]+/bin/bash|\$\{[^}]+\}/bin/bash", program):
            report.fail(
                "readiness",
                f"{where}: `{entry}` does not start the script with bash by absolute path; its "
                "`#!/usr/bin/env bash` would search the enrollment agent's PATH as root",
            )
        return
    report.fail("readiness", f"{where}: no ExecStartPre= runs install-imds-firewall.sh --verify before the agent starts")


def check_agent_unit(tree: Tree) -> None:
    report = tree.report
    unit = parse_unit(tree.text(AGENT_UNIT) or "")
    binds = unit_values(unit, "Unit", "BindsTo") + unit_values(unit, "Unit", "Requires")
    if UNIT_NAME not in binds:
        report.fail(
            "readiness",
            f"{AGENT_UNIT} is not bound to {UNIT_NAME} (BindsTo=/Requires=): the enrollment agent, which "
            "starts every session, starts whether or not the guard is up",
        )
    if UNIT_NAME not in unit_values(unit, "Unit", "After"):
        report.fail("readiness", f"{AGENT_UNIT} is not ordered After={UNIT_NAME}: it may start before the guard")
    check_readiness_exec(report, AGENT_UNIT, unit_entries(unit, "Service", "ExecStartPre"))


def check_installer(tree: Tree) -> None:
    report = tree.report
    code = shell_code(tree.text(INSTALLER) or "")
    if not re.search(
        r"^\s*install\b[^\n]*\s-m\s*0?755\b[^\n]*install-imds-firewall\.sh\"?\s+\"?" + re.escape(INSTALLED_SCRIPT),
        code,
        re.M,
    ):
        report.fail("installed", f"{INSTALLER} does not install install-imds-firewall.sh as {INSTALLED_SCRIPT} (mode 0755)")
    units = re.search(r"^\s*units=\(([^)]*)\)", code, re.M)
    if not units or UNIT_NAME not in units.group(1).split():
        report.fail("installed", f"{INSTALLER} does not install and enable {UNIT_NAME} with the other units")
    if not re.search(r'systemctl enable "\$\{units\[@\]\}"', code):
        report.fail("installed", f"{INSTALLER} no longer enables its units")
    required = re.search(r"^\s*for unit in ([^;\n]*);", code, re.M)
    if not required or not all(name in required.group(1).split() for name in FIREWALL_FILES):
        report.fail("installed", f"{INSTALLER} does not refuse to run without the firewall's files in UNIT_DIR")


def check_dockerfile(tree: Tree) -> None:
    report = tree.report
    instructions = dockerfile_instructions(tree.text(DOCKERFILE) or "")
    copies = [args for name, args in instructions if name == "COPY" and INSTALLER_NAME in args]
    if not copies:
        report.fail("installed", f"{DOCKERFILE} no longer copies {INSTALLER_NAME}")
    for args in copies:
        for name in FIREWALL_FILES:
            if name not in args.split():
                report.fail("installed", f"{DOCKERFILE}: the COPY of {INSTALLER_NAME} leaves out {name}")
    packages = " ".join(args for name, args in instructions if name == "RUN" and "apt-get install" in args)
    if not re.search(r"(?<![\w-])(iptables|nftables)(?![\w-])", packages):
        report.fail("installed", f"{DOCKERFILE} installs neither iptables nor nftables, so the guard has no tool")


def check_packer(tree: Tree) -> None:
    report = tree.report
    text = tree.text(PACKER) or ""
    uploads = []
    for body in hcl_blocks(text, r'provisioner\s+"file"'):
        sources = re.search(r"sources\s*=\s*\[(.*?)\]", body, re.S)
        listed = nix_strings(sources.group(1)) if sources else []
        if f"${{local.session_services_dir}}/{INSTALLER_NAME}" in listed:
            uploads.append(listed)
    if not uploads:
        report.fail("installed", f"{PACKER} no longer uploads {INSTALLER_NAME}")
    for listed in uploads:
        for name in FIREWALL_FILES:
            if f"${{local.session_services_dir}}/{name}" not in listed:
                report.fail("installed", f"{PACKER}: the upload of {INSTALLER_NAME} leaves out {name}")


def check_nsp10(tree: Tree) -> None:
    report = tree.report
    code = shell_code(tree.text(NSP10) or "")
    staging = [line for line in code.splitlines() if re.match(r"\s*cp\s", line) and INSTALLER_NAME in line]
    if not staging:
        report.fail("installed", f"{NSP10} no longer stages {INSTALLER_NAME} for the guest")
    for line in staging:
        for name in FIREWALL_FILES:
            if f"$SERVICES_DIR/{name}" not in line:
                report.fail("installed", f"{NSP10}: staging {INSTALLER_NAME} leaves out {name}")


def check_plain_base(tree: Tree) -> None:
    report = tree.report
    text = tree.text(PLAIN_BASE) or ""
    entries = dict(
        re.findall(r'ProvisioningFile\s*\{\s*name:\s*"([^"]+)",\s*contents:\s*include_bytes!\(\s*"([^"]+)"\s*\)', text)
    )
    if INSTALLER_NAME not in entries:
        report.fail("installed", f"{PLAIN_BASE} no longer compiles in {INSTALLER_NAME}")
    for name in FIREWALL_FILES:
        if not entries.get(name, "").endswith(f"{SERVICES_DIR}/{name}"):
            report.fail(
                "installed",
                f"{PLAIN_BASE}: PROVISIONING_FILES leaves out {name}, so a plain instance the launcher "
                "turns into a session guest gets no guard (or no session at all)",
            )
    sources = tree.text(NIX_RUST_SOURCES) or ""
    if f"../{SERVICES_DIR}/{INSTALLER_NAME}" in sources:
        for name in FIREWALL_FILES:
            if not re.search(rf"^\s*\.\./{re.escape(SERVICES_DIR)}/{re.escape(name)}\s*$", sources, re.M):
                report.fail(
                    "installed",
                    f"{NIX_RUST_SOURCES}: the Rust source filter leaves out {SERVICES_DIR}/{name}, which "
                    f"{PLAIN_BASE} compiles in",
                )


def check_nixos(tree: Tree) -> None:
    report = tree.report
    base = nix_code(tree.text(NIXOS_BASE) or "")
    imports = nix_attr_list(base, r"\bimports") or ""
    if "./nixos-modules/ah-imds-firewall.nix" not in imports.split():
        report.fail("installed", f"{NIXOS_BASE} does not import {NIXOS_MODULE}")
    if not re.search(r"services\.agent-harbor\.imds-firewall\.enable\s*=\s*true\s*;", base):
        report.fail("installed", f"{NIXOS_BASE} does not enable services.agent-harbor.imds-firewall")

    text = tree.text(NIXOS_MODULE)
    if text is None:
        report.fail("installed", f"{NIXOS_MODULE} is missing: the NixOS image has no IMDS firewall")
        return
    module = nix_code(text)
    if "../../" + SCRIPT not in module:
        report.fail("installed", f"{NIXOS_MODULE} does not run the repository's {SCRIPT}")
    # Any Condition*=/Assert*= (unitConfig.ConditionX, or a key of a unitConfig
    # block); other unitConfig keys, DefaultDependencies among them, are fine.
    if re.search(r"\b(?:Condition|Assert)\w*\s*=", module):
        report.fail("lookup", f"{NIXOS_MODULE} gives the firewall unit a condition: a failed one skips it silently")
    for line in module.splitlines():
        if FIXED_TOOL_PATH.search(line):
            report.fail("lookup", f"{NIXOS_MODULE} names the firewall tool by a fixed path: `{line.strip()}`")
    packages = nix_attr_list(module, r"environment\.systemPackages") or ""
    if not re.search(r"networking\.firewall\.package|pkgs\.iptables|pkgs\.nftables", packages):
        report.fail(
            "lookup",
            f"{NIXOS_MODULE} does not put the firewall tool in the system profile "
            "(/run/current-system/sw/bin), where the script's lookup finds it",
        )
    wanted = nix_attr_list(module, r"systemd\.services\.ah-imds-firewall\s*=\s*\{(?:.|\n)*?wantedBy") or ""
    if not nix_strings(wanted):
        report.fail("installed", f"{NIXOS_MODULE}: ah-imds-firewall is wanted by no target, so it never starts")

    daemon = r"systemd\.services\.ah-enrollment-daemon"
    binds = (nix_attr_list(module, daemon + r"\.bindsTo") or "") + (nix_attr_list(module, daemon + r"\.requires") or "")
    if UNIT_NAME not in nix_strings(binds):
        report.fail("readiness", f"{NIXOS_MODULE}: ah-enrollment-daemon is not bound to {UNIT_NAME} (bindsTo/requires)")
    if UNIT_NAME not in nix_strings(nix_attr_list(module, daemon + r"\.after") or ""):
        report.fail("readiness", f"{NIXOS_MODULE}: ah-enrollment-daemon is not ordered after {UNIT_NAME}")
    pre = nix_attr_list(module, daemon + r"\.serviceConfig\.ExecStartPre") or ""
    check_readiness_exec(report, f"{NIXOS_MODULE} (ah-enrollment-daemon)", nix_strings(pre))


def check_same_file(tree: Tree) -> None:
    for legacy, current in ((LEGACY_SCRIPT, SCRIPT), (LEGACY_UNIT, UNIT)):
        if tree.exists(legacy) and tree.exists(current):
            if (tree.root / legacy).read_bytes() != (tree.root / current).read_bytes():
                tree.report.fail("installed", f"{legacy} differs from {current}: two copies of the guard can drift")


def tracked_files(root: Path) -> list[str]:
    """Tracked files of a checkout, or every file of a scratch tree."""
    if (root / ".git").exists():
        out = subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z"], capture_output=True, text=True, timeout=120, check=True
        )
        return [p for p in out.stdout.split("\0") if p]
    return [str(p.relative_to(root)) for p in root.rglob("*") if p.is_file()]


def check_inventory(tree: Tree) -> None:
    report = tree.report
    for definition in (*UBUNTU_DEFINITIONS, INSTALLER, NIXOS_BASE):
        if not tree.exists(definition):
            report.fail("inventory", f"{definition} is missing; update this contract's list of image definitions")
    for relative in tracked_files(tree.root):
        if relative.endswith(PROSE_SUFFIXES) or "/" not in relative and relative.endswith(".json"):
            continue
        path = tree.root / relative
        if path.is_symlink() or not path.is_file() or path.stat().st_size > 2_000_000:
            continue
        try:
            text = path.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        if INSTALLER_NAME in text and relative not in INSTALLER_MENTIONS_ALLOWED and relative not in UBUNTU_DEFINITIONS:
            if not relative.startswith(("docs/", "specs/", "milestones/", "issues/")):
                report.fail(
                    "inventory",
                    f"{relative} runs or names {INSTALLER_NAME} but is not one of the image definitions "
                    "this contract covers; add it (and hand it the firewall's files)",
                )
        if relative.endswith(".nix") and relative not in NIX_SESSION_DEFINITIONS and not relative.startswith(NIX_TEST_PREFIXES):
            code = nix_code(text)
            enables = re.search(r"enrollment-daemon(?:\s*=\s*\{[^}]*|\.)enable\s*=\s*(?:lib\.mk\w+\s*)?true", code)
            if (enables or "server enrollment-agent" in code) and not re.search(
                r"ah-linux-nixos-base\.nix|ah-imds-firewall", code
            ):
                report.fail(
                    "inventory",
                    f"{relative} runs the enrollment agent (which starts sessions) without the NixOS base "
                    "image or the IMDS firewall module: a session image without the guard",
                )


def check(root: Path, report: Report) -> None:
    tree = Tree(root, report)
    check_inventory(tree)
    script = pick(tree, SCRIPT, LEGACY_SCRIPT, "firewall script")
    unit = pick(tree, UNIT, LEGACY_UNIT, "firewall unit")
    if script:
        check_script(tree, script)
    else:
        report.fail("installed", "install-imds-firewall.sh exists nowhere")
    if unit:
        check_firewall_unit(tree, unit)
    else:
        report.fail("installed", f"{UNIT_NAME} exists nowhere")
    check_same_file(tree)
    check_installer(tree)
    check_dockerfile(tree)
    check_packer(tree)
    check_nsp10(tree)
    check_plain_base(tree)
    check_agent_unit(tree)
    check_nixos(tree)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="repository root to check")
    parser.add_argument("--log", type=Path, help="log file (default: a new file in the temporary directory)")
    args = parser.parse_args(argv)
    report = Report()
    check(args.root.resolve(), report)
    if args.log:
        log_path = args.log
    else:
        fd, name = tempfile.mkstemp(prefix="check-session-image-imds-firewall.", suffix=".log")
        os.close(fd)
        log_path = Path(name)
    log_path.write_text("\n".join(report.lines) + "\n", encoding="utf-8")
    if report.failures:
        for failure in report.failures:
            print(f"FAIL {failure}", file=sys.stderr)
        print(
            f"{len(report.failures)} session image IMDS firewall check(s) failed\n"
            f"log: {log_path} ({log_path.stat().st_size} bytes)",
            file=sys.stderr,
        )
        return 1
    print("session image IMDS firewall: OK (AWS AMI, Ubuntu OCI, NSP10 VM, plain-base guest, NixOS)")
    if not args.log:
        log_path.unlink()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
