#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The emergency lane refuses a Mac its development profile does not list.

specs/Packaging.md PKG-AREQ8 items 3 and 8 (BPP-M4 deliverables (a) and
(d)): a development-signed build that claims the FSKit entitlements launches
only on a Mac whose provisioning UDID is in the development provisioning
profile, so the emergency lane refuses to produce a bundle for any other Mac,
names the missing UDID, and points at the last CI-signed app instead.

The gate is `scripts/fleet_sign_macos.py dev-profile-device-gate`; these tests
run it as the lane will, as a subprocess, and its decision function directly.

Why fakes are used (each mock must be justified, shared agent instructions):
the provisioning profiles are plain property lists. A real profile is a CMS
envelope signed by Apple that only macOS's `security cms -D` opens, and the
Apple Development profiles do not exist yet (BPP-M4 (e)); the gate reads the
property list inside the envelope (`ProvisionedDevices`,
`ProvisionsAllDevices`), which is what the fixtures are. Nothing else is
faked.
"""

from __future__ import annotations

import datetime as dt
import importlib.util
import plistlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HELPER = ROOT / "scripts" / "fleet_sign_macos.py"

# An Apple silicon Mac's provisioning UDID and an Intel-era 40-hex one.
M4_UDID = "00008112-001A2B3C4D5E6F7A"
M3_UDID = "00008122-000C11D22E33F44B"
OLD_UDID = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"
LAST_CI = "AgentHarbor-0123456789ab-arm64.zip (pin 0123456789abcdef0123456789abcdef01234567)"


def load_helper():
    spec = importlib.util.spec_from_file_location("fleet_sign_macos", HELPER)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    sys.modules["fleet_sign_macos"] = module
    spec.loader.exec_module(module)
    return module


def profile(devices: list[str] | None, all_devices: bool = False) -> dict:
    body: dict = {
        "Name": "Agent Harbor Development",
        "ExpirationDate": dt.datetime(2027, 6, 1, tzinfo=dt.timezone.utc),
        "TeamIdentifier": ["22N368X833"],
    }
    if devices is not None:
        body["ProvisionedDevices"] = devices
    if all_devices:
        body["ProvisionsAllDevices"] = True
    return body


class GateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.helper = load_helper()
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def write(self, name: str, body: dict) -> Path:
        path = Path(self.tmp.name) / name
        path.write_bytes(plistlib.dumps(body))
        return path

    def gate(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, str(HELPER), "dev-profile-device-gate", *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_a_listed_mac_is_accepted(self) -> None:
        path = self.write("dev.mobileprovision", profile([M3_UDID, M4_UDID]))
        result = self.gate("--profile", str(path), "--udid", M4_UDID, "--last-ci-signed", LAST_CI)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(M4_UDID, result.stdout)

    def test_the_udid_is_compared_without_regard_to_case(self) -> None:
        path = self.write("dev.mobileprovision", profile([OLD_UDID.upper()]))
        result = self.gate("--profile", str(path), "--udid", OLD_UDID, "--last-ci-signed", LAST_CI)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_an_unlisted_mac_is_refused_naming_the_udid_and_the_last_ci_signed_app(self) -> None:
        path = self.write("dev.mobileprovision", profile([M3_UDID]))
        result = self.gate("--profile", str(path), "--udid", M4_UDID, "--last-ci-signed", LAST_CI)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(M4_UDID, result.stderr)
        self.assertIn(LAST_CI, result.stderr)
        self.assertIn("Agent Harbor Development", result.stderr)
        self.assertEqual(result.stdout, "", "a refused gate produces nothing to sign with")

    def test_a_profile_listing_no_devices_is_refused(self) -> None:
        for body in (profile(None), profile([])):
            path = self.write("dev.mobileprovision", body)
            result = self.gate("--profile", str(path), "--udid", M4_UDID, "--last-ci-signed", LAST_CI)
            self.assertNotEqual(result.returncode, 0, body)
            self.assertIn(M4_UDID, result.stderr)

    def test_a_profile_for_all_devices_is_not_a_development_profile(self) -> None:
        # A Developer ID profile provisions every device; in the emergency
        # lane it means the wrong profile was rendered into its secret.
        path = self.write("dev.mobileprovision", profile([M4_UDID], all_devices=True))
        result = self.gate("--profile", str(path), "--udid", M4_UDID, "--last-ci-signed", LAST_CI)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not a development profile", result.stderr)

    def test_a_malformed_udid_is_refused_before_the_profile_is_read(self) -> None:
        missing = Path(self.tmp.name) / "absent.mobileprovision"
        for udid in ("", "m4", "00008112-001A2B3C4D5E6F7A\n", "../../etc/passwd"):
            result = self.gate("--profile", str(missing), "--udid", udid, "--last-ci-signed", LAST_CI)
            self.assertNotEqual(result.returncode, 0, udid)
            self.assertIn("provisioning UDID", result.stderr, udid)

    def test_the_decision_function_names_both_facts(self) -> None:
        with self.assertRaises(self.helper.FleetSignError) as caught:
            self.helper.check_profile_device(profile([M3_UDID]), M4_UDID, LAST_CI)
        message = str(caught.exception)
        self.assertIn(M4_UDID, message)
        self.assertIn(LAST_CI, message)
        self.assertEqual(
            self.helper.check_profile_device(profile([M4_UDID.lower()]), M4_UDID, LAST_CI),
            "Agent Harbor Development",
        )


if __name__ == "__main__":
    unittest.main()
