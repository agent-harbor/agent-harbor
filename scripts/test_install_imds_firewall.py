# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests of scripts/install-imds-firewall.sh, the IMDS-leak guard of the
session images (specs/Cloud-VM-Bootstrap-Wire.md § 6).

The install path runs against stub `id`, `iptables` and `ip6tables` on
`PATH`: the stubs record every iptables command instead of changing the
host's firewall, so no root and no network namespace are needed. Each test
writes one log under .result/test-logs/install-imds-firewall/ and names it
on failure.

Run: just test-install-imds-firewall, or, from the repository root,
python3 -m unittest -q scripts.test_install_imds_firewall
"""

from __future__ import annotations

import shutil
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "install-imds-firewall.sh"
LOG_DIR = ROOT / ".result" / "test-logs" / "install-imds-firewall"

# The stub `id`: `id -u` answers 0 (the install path requires root); `id -u
# <user>` answers the UID of a user in USERS and fails for any other.
STUB_ID = textwrap.dedent(
    """\
    #!/usr/bin/env bash
    declare -A USERS=([root]=0 [ah-enroll]=602 [spire-agent]=603 [systemd-resolve]=153)
    [[ "$1" == "-u" ]] || exit 2
    if [[ $# -eq 1 ]]; then echo 0; exit 0; fi
    for u in $STUB_ID_MISSING; do [[ "$2" == "$u" ]] && exit 1; done
    [[ -n "${USERS[$2]:-}" ]] || exit 1
    echo "${USERS[$2]}"
    """
)

# The stub iptables/ip6tables: records `<name> <args>` and succeeds.
STUB_IPTABLES = textwrap.dedent(
    """\
    #!/usr/bin/env bash
    echo "$(basename "$0") $*" >> "$STUB_IPTABLES_LOG"
    """
)


class InstallImdsFirewallTest(unittest.TestCase):
    def setUp(self) -> None:
        LOG_DIR.mkdir(parents=True, exist_ok=True)
        self.log = LOG_DIR / f"{self._testMethodName}.log"
        self.log.write_text("")
        self.stubs = Path(tempfile.mkdtemp(prefix="imds-firewall-stubs-"))
        self.addCleanup(shutil.rmtree, self.stubs, ignore_errors=True)
        for name, body in (
            ("id", STUB_ID),
            ("iptables", STUB_IPTABLES),
            ("ip6tables", STUB_IPTABLES),
        ):
            path = self.stubs / name
            path.write_text(body)
            path.chmod(0o755)
        self.recorded = self.stubs / "iptables.log"

    def run_script(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        full_env = {
            "PATH": f"{self.stubs}:/usr/bin:/bin",
            "STUB_IPTABLES_LOG": str(self.recorded),
            "STUB_ID_MISSING": "",
            **env,
        }
        result = subprocess.run(
            ["bash", str(SCRIPT), *args],
            env=full_env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        commands = self.recorded.read_text() if self.recorded.exists() else ""
        with self.log.open("a") as log:
            log.write(
                f"$ {' '.join(args) or '(install)'} env={env}\n"
                f"exit {result.returncode}\n--- stdout\n{result.stdout}\n"
                f"--- stderr\n{result.stderr}\n--- iptables commands\n{commands}\n"
            )
        return result

    def commands(self) -> list[str]:
        return self.recorded.read_text().splitlines() if self.recorded.exists() else []

    def where(self) -> str:
        return f"log: {self.log} ({self.log.stat().st_size} bytes)"

    def assert_guard(self, family: str, target: str, exempt: list[str]) -> None:
        """The chain of `family` exempts exactly `exempt`, rejects the rest,
        and OUTPUT jumps to it for `target`."""
        commands = [c for c in self.commands() if c.startswith(f"{family} ")]
        returns = [
            c.split("--uid-owner ")[1].split()[0] for c in commands if "-j RETURN" in c
        ]
        self.assertEqual(returns, exempt, self.where())
        self.assertTrue(
            any("-A AH_IMDS_GUARD -j REJECT" in c for c in commands), self.where()
        )
        self.assertIn(f"{family} -A OUTPUT -d {target} -j AH_IMDS_GUARD", commands, self.where())

    def test_check_syntax_keeps_its_contract(self) -> None:
        """The assertions of ah-cli's bootstrap_leak_smoke
        (install_imds_firewall_script_check_syntax) on --check-syntax."""
        result = self.run_script("--check-syntax")
        self.assertEqual(result.returncode, 2, self.where())
        out = result.stdout
        for needle in (
            "169.254.169.254",
            "fd00:ec2::254",
            "AH_IMDS_GUARD",
            "--uid-owner 1001",
            "--uid-owner 1002",
            "REJECT",
            "admin-prohibited",
            "-A OUTPUT",
            "-j AH_IMDS_GUARD",
        ):
            self.assertIn(needle, out, self.where())
        self.assertEqual(subprocess.run(["bash", "-n", str(SCRIPT)], check=False).returncode, 0)

    def test_a_rerun_detaches_the_jump_before_deleting_the_chain(self) -> None:
        """OUTPUT's jump goes first: a chain OUTPUT still jumps to cannot be
        deleted, and the re-run then died at `-N` with the chain flushed."""
        lines = self.run_script("--check-syntax").stdout.splitlines()
        for family, target in (("iptables", "169.254.169.254"), ("ip6tables", "fd00:ec2::254")):
            order = [
                next(i for i, line in enumerate(lines) if line.startswith(f"{family} {op}"))
                for op in (f"-D OUTPUT -d {target}", "-F AH_IMDS_GUARD", "-X AH_IMDS_GUARD", "-N AH_IMDS_GUARD")
            ]
            self.assertEqual(order, sorted(order), f"{family}: {lines}")

    def test_install_exempts_the_service_users(self) -> None:
        result = self.run_script()
        self.assertEqual(result.returncode, 0, self.where())
        self.assert_guard("iptables", "169.254.169.254", ["602", "603"])
        self.assert_guard("ip6tables", "fd00:ec2::254", ["602", "603"])

    def test_a_missing_user_is_not_exempted_and_the_guard_still_installs(self) -> None:
        """A missing account is not exempted and every other one still is,
        wherever it stands in the list. The installer used to stop at the
        first missing account before printing any UID, so the guard then
        exempted no account at all."""
        for missing, kept in (("ah-enroll", ["603"]), ("spire-agent", ["602"])):
            with self.subTest(missing=missing):
                self.recorded.unlink(missing_ok=True)
                result = self.run_script(STUB_ID_MISSING=missing)
                self.assertEqual(result.returncode, 0, self.where())
                self.assertIn(f"user '{missing}' not found", result.stderr, self.where())
                self.assert_guard("iptables", "169.254.169.254", kept)
                self.assert_guard("ip6tables", "fd00:ec2::254", kept)

    def test_no_existing_user_rejects_everyone(self) -> None:
        result = self.run_script(STUB_ID_MISSING="ah-enroll spire-agent")
        self.assertEqual(result.returncode, 0, self.where())
        self.assert_guard("iptables", "169.254.169.254", [])
        self.assert_guard("ip6tables", "fd00:ec2::254", [])

    def test_the_allowed_users_override(self) -> None:
        """The NixOS session image names its own accounts."""
        result = self.run_script(AH_IMDS_ALLOWED_USERS="ah-enroll  systemd-resolve")
        self.assertEqual(result.returncode, 0, self.where())
        self.assert_guard("iptables", "169.254.169.254", ["602", "153"])
        self.assert_guard("ip6tables", "fd00:ec2::254", ["602", "153"])

    def test_install_requires_root(self) -> None:
        stub = self.stubs / "id"
        stub.write_text("#!/usr/bin/env bash\necho 1000\n")
        stub.chmod(0o755)
        result = self.run_script()
        self.assertEqual(result.returncode, 1, self.where())
        self.assertEqual(self.commands(), [], self.where())


if __name__ == "__main__":
    unittest.main()
