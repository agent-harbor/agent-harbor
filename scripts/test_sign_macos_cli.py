#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for `scripts/sign-macos-cli.sh` (decision Q108's signing follow-up,
specs/Remote-LLM-Proxy-Trust.md § Keychain access after an upgrade).

The script signs a Nix-built `ah` package with the team's Apple identity on a
Mac. What is tested here is everything that does not need a Mac: which files
it signs and how (the `codesign` command lines), that it refuses an identity
that cannot give the binaries a `teamid:` Keychain partition, that it
installs a rewritten, signed copy and never touches the source, and that no
secret reaches its output.

Why fakes are used (the repository asks for every mock to be justified):

* `codesign`, `security` and `nix-store` are replaced by one stub that
  records each command line and answers as the real tool would for the
  scenario (`security find-identity` listings, `codesign -dvv` details).
  The real tools exist only on macOS, need a signing identity that a test
  must never use, and the logic under test is the script's decisions around
  them, which the recorded command lines show exactly.
* The package is a synthetic store output: Mach-O files are recognised by
  their magic number, which the fixtures carry, and the makeWrapper script
  is reproduced in the form makeWrapper writes.

Run with `python3 -m unittest scripts.test_sign_macos_cli` from the
repository root (`just test-sign-macos-cli`). Each test writes its full
output to a log file and prints the path only on failure.
"""

from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
SCRIPT = SCRIPTS / "sign-macos-cli.sh"

# A made-up team identifier and identity, naming no real team or person.
TEAM = "TEAM000001"
SHA1 = "0123456789ABCDEF0123456789ABCDEF01234567"
DEV_IDENTITY_LINE = f'  1) {SHA1} "Apple Development: Test Signer (TEST000001)"'
DEVID_IDENTITY_LINE = f'  1) {SHA1} "Developer ID Application: Test Company ({TEAM})"'
SELF_SIGNED_LINE = f'  1) {SHA1} "Self-Signed Code Signing"'

MACHO = b"\xcf\xfa\xed\xfe" + b"\x00" * 60
SECRET = "do-not-print-this-keychain-password"

STUB = r"""#!/usr/bin/env python3
import json, os, sys
tool = os.path.basename(sys.argv[0])
with open(os.environ["STUB_LOG"], "a") as log:
    log.write(json.dumps([tool] + sys.argv[1:]) + "\n")
if tool == "security":
    print(os.environ.get("STUB_IDENTITIES", ""))
    sys.exit(0)
if tool == "nix-store":
    sys.exit(0)
# codesign
args = sys.argv[1:]
if "--sign" in args:
    if os.environ.get("STUB_SIGN_FAIL") == "1":
        print("errSecInternalComponent", file=sys.stderr)
        sys.exit(1)
    with open(args[-1], "ab") as signed:
        signed.write(b"\nSIGNED-BY-STUB\n")
    sys.exit(0)
if "--verify" in args:
    sys.exit(0)
if "-dvv" in args:
    print("Executable=" + args[-1], file=sys.stderr)
    print("Authority=" + os.environ.get("STUB_AUTHORITY", "Apple Development: Test"), file=sys.stderr)
    print("TeamIdentifier=" + os.environ.get("STUB_TEAM", "TEAM000001"), file=sys.stderr)
    sys.exit(0)
sys.exit(2)
"""


class SignMacosCliTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="sign-macos-cli-test-"))
        self.log_path = self.tmp / "test.log"
        self.log = self.log_path.open("w")
        self.store = self.tmp / "nix" / "store"
        self.source = self.make_package("aaaa-agent-harbor-cli-0.6.17")
        self.root = self.tmp / "signed-cli"
        self.tools = self.tmp / "tools"
        self.tools.mkdir()
        for tool in ("codesign", "security", "nix-store"):
            path = self.tools / tool
            path.write_text(STUB)
            path.chmod(0o755)
        self.calls_path = self.tmp / "calls.jsonl"

    def tearDown(self) -> None:
        self.log.close()
        failed = any(error for _, error in self._outcome.result.errors) or any(
            error for _, error in self._outcome.result.failures
        )
        if failed:
            print(f"\nlog: {self.log_path} ({self.log_path.stat().st_size} bytes)")
        else:
            shutil.rmtree(self.tmp, ignore_errors=True)

    def make_package(self, name: str) -> Path:
        """A synthetic `ah` package output as nix/packages.nix builds it."""
        out = self.store / name
        (out / "bin").mkdir(parents=True)
        (out / "lib").mkdir()
        for binary in (".ah-wrapped", "llm-api-proxy", "ah-command-relay"):
            path = out / "bin" / binary
            path.write_bytes(MACHO + binary.encode())
            path.chmod(0o555)
        wrapper = out / "bin" / "ah"
        wrapper.write_text(
            "#! /nix/store/xxxx-bash/bin/bash -e\n"
            "export AH_SANDBOX_TOOLS_DIR=${AH_SANDBOX_TOOLS_DIR-'/nix/store/yyyy-sandbox-tools'}\n"
            f'exec -a "$0" "{out}/bin/.ah-wrapped"  "$@" \n'
        )
        wrapper.chmod(0o555)
        shim = out / "lib" / "libah_command_trace_shim.dylib"
        shim.write_bytes(MACHO + b"shim")
        shim.chmod(0o444)
        return out

    def run_script(self, *args: str, **env: str) -> subprocess.CompletedProcess:
        environment = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.tmp / "home"),
            "STUB_LOG": str(self.calls_path),
            "STUB_IDENTITIES": DEV_IDENTITY_LINE + "\n     1 valid identities found",
            "AH_MACOS_SKIP_PLATFORM_CHECK": "true",
            "AH_MACOS_CODESIGN_BIN": str(self.tools / "codesign"),
            "AH_MACOS_SECURITY_BIN": str(self.tools / "security"),
            "AH_NIX_STORE_BIN": str(self.tools / "nix-store"),
            "NIX_STORE": str(self.store),
            "CODESIGN_IDENTITY": SHA1,
            "CODESIGN_KEYCHAIN_PASSWORD": SECRET,
        }
        environment.update(env)
        for key, value in list(environment.items()):
            if value is None:
                del environment[key]
        command = ["bash", str(SCRIPT), "--source", str(self.source), "--install-root", str(self.root), *args]
        result = subprocess.run(command, env=environment, capture_output=True, text=True, timeout=60)
        self.log.write(f"$ {command}\nexit {result.returncode}\n--- stdout\n{result.stdout}\n--- stderr\n{result.stderr}\n")
        self.log.flush()
        return result

    def calls(self) -> list[list[str]]:
        if not self.calls_path.exists():
            return []
        return [json.loads(line) for line in self.calls_path.read_text().splitlines()]

    def sign_calls(self) -> list[list[str]]:
        return [call for call in self.calls() if call[0] == "codesign" and "--sign" in call]

    # ---- refusals ----------------------------------------------------------

    def test_refuses_without_an_identity(self) -> None:
        result = self.run_script(CODESIGN_IDENTITY="")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("CODESIGN_IDENTITY is not set", result.stderr)
        self.assertIn("just user-setup", result.stderr)
        self.assertEqual(self.sign_calls(), [])
        self.assertFalse(self.root.exists())

    def test_refuses_the_ad_hoc_identity(self) -> None:
        result = self.run_script("--identity", "-")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cdhash:", result.stderr)
        self.assertEqual(self.sign_calls(), [])

    def test_refuses_an_identity_the_keychain_does_not_have(self) -> None:
        result = self.run_script(STUB_IDENTITIES="     0 valid identities found")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("is not a valid code-signing identity", result.stderr)
        self.assertEqual(self.sign_calls(), [])

    def test_refuses_an_identity_that_is_not_an_apple_team_certificate(self) -> None:
        result = self.run_script(STUB_IDENTITIES=SELF_SIGNED_LINE)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not an Apple Development or Developer ID Application", result.stderr)
        self.assertIn("cdhash:", result.stderr)
        self.assertEqual(self.sign_calls(), [])
        self.assertFalse(self.root.exists())

    def test_refuses_a_package_without_a_macho_ah(self) -> None:
        (self.source / "bin" / ".ah-wrapped").chmod(0o644)
        (self.source / "bin" / ".ah-wrapped").write_text("#!/bin/sh\n")
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no Mach-O ah", result.stderr)
        self.assertEqual(self.sign_calls(), [])

    def test_refuses_to_run_off_a_mac(self) -> None:
        result = self.run_script(AH_MACOS_SKIP_PLATFORM_CHECK="false")
        if os.uname().sysname == "Darwin":
            self.skipTest("this host is a Mac")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must run on the Mac", result.stderr)

    def test_refuses_a_signature_of_another_team_and_installs_nothing(self) -> None:
        result = self.run_script("--team", "TEAM000002")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not TEAM000002", result.stderr)
        self.assertFalse((self.root / "current").exists())
        self.assertFalse((self.root / self.source.name).exists())
        self.assertEqual([p.name for p in self.root.iterdir()], [], "the stage is removed")

    def test_refuses_a_signature_without_a_team(self) -> None:
        result = self.run_script(STUB_TEAM="not set")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no TeamIdentifier", result.stderr)
        self.assertFalse((self.root / "current").exists())

    def test_a_failed_signing_names_the_locked_keychain_and_installs_nothing(self) -> None:
        result = self.run_script(STUB_SIGN_FAIL="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("keychain is locked", result.stderr)
        self.assertFalse((self.root / "current").exists())

    # ---- what is signed, and how -----------------------------------------

    def test_dry_run_prints_the_plan_and_changes_nothing(self) -> None:
        result = self.run_script("--dry-run")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.sign_calls(), [])
        self.assertFalse(self.root.exists())
        dest = self.root / self.source.name
        for binary, identifier in (
            (".ah-wrapped", "com.agentharbor.ah"),
            ("llm-api-proxy", "com.agentharbor.llm-api-proxy"),
            ("ah-command-relay", "com.agentharbor.ah-command-relay"),
        ):
            self.assertIn(f"--identifier {identifier} --timestamp=none {dest}/bin/{binary}", result.stdout)
        self.assertNotIn("runtime", result.stdout)
        self.assertIn(f"Rewrite {dest}/bin/ah to exec {dest}/bin/.ah-wrapped", result.stdout)

    def test_signs_a_copy_and_installs_it_as_current(self) -> None:
        before = {path: path.read_bytes() for path in self.source.rglob("*") if path.is_file()}
        result = self.run_script("--keychain", "/tmp/build.keychain-db", APPLE_DEVELOPMENT_TEAM=TEAM)
        self.assertEqual(result.returncode, 0, result.stderr)
        dest = self.root / self.source.name

        # Exactly the Mach-O executables of bin/ are signed, in the copy, with
        # a stable identifier, no secure timestamp, the keychain, and no
        # hardened runtime; the wrapper script and the dylib are not.
        signed = {Path(call[-1]).name: call for call in self.sign_calls()}
        self.assertEqual(
            sorted(signed), [".ah-wrapped", "ah-command-relay", "llm-api-proxy"], signed
        )
        for binary, identifier in (
            (".ah-wrapped", "com.agentharbor.ah"),
            ("ah-command-relay", "com.agentharbor.ah-command-relay"),
            ("llm-api-proxy", "com.agentharbor.llm-api-proxy"),
        ):
            call = signed[binary]
            self.assertEqual(
                call[:-1],
                [
                    "codesign", "--force", "--sign", SHA1,
                    "--keychain", "/tmp/build.keychain-db",
                    "--identifier", identifier, "--timestamp=none",
                ],
            )
            # Signed in the staging copy, never in the store.
            staged = Path(call[-1])
            self.assertTrue(staged.parent.parent.name.startswith(".staging."), call)
            self.assertEqual(staged.parent.parent.parent, self.root, call)
        self.assertFalse(any("runtime" in arg for call in self.calls() for arg in call))
        security = [call for call in self.calls() if call[0] == "security"]
        self.assertEqual(security, [["security", "find-identity", "-v", "-p", "codesigning", "/tmp/build.keychain-db"]])

        # Installed: signed copies, the wrapper exec'ing the signed copy,
        # the dylib copied as is, current pointing at it, a GC root.
        for binary in (".ah-wrapped", "llm-api-proxy", "ah-command-relay"):
            self.assertTrue((dest / "bin" / binary).read_bytes().endswith(b"SIGNED-BY-STUB\n"), binary)
        wrapper = (dest / "bin" / "ah").read_text()
        self.assertIn(f'"{dest}/bin/.ah-wrapped"', wrapper)
        self.assertNotIn(f"{self.source}/bin/.ah-wrapped", wrapper)
        self.assertIn("/nix/store/yyyy-sandbox-tools", wrapper, "other references are kept")
        self.assertTrue(os.access(dest / "bin" / "ah", os.X_OK))
        self.assertEqual(
            (dest / "lib" / "libah_command_trace_shim.dylib").read_bytes(), MACHO + b"shim"
        )
        self.assertEqual(os.readlink(self.root / "current"), self.source.name)
        gc_roots = [call for call in self.calls() if call[0] == "nix-store"]
        self.assertEqual(
            gc_roots,
            [["nix-store", "--add-root", f"{dest}/.source-gcroot", "--indirect", "--realise", str(self.source)]],
        )
        self.assertIn(f"{self.root}/current/bin/ah", result.stdout)
        self.assertIn("ah health fix-proxy-trust", result.stdout)
        self.assertEqual([p.name for p in self.root.iterdir() if p.name.startswith(".")], [])

        # The source is untouched.
        after = {path: path.read_bytes() for path in self.source.rglob("*") if path.is_file()}
        self.assertEqual(before, after)

    def test_a_result_link_is_resolved_to_its_store_path(self) -> None:
        link = self.tmp / "result"
        link.symlink_to(self.source)
        result = self.run_script("--source", str(link))
        self.assertEqual(result.returncode, 0, result.stderr)
        dest = self.root / self.source.name
        self.assertIn(f'"{dest}/bin/.ah-wrapped"', (dest / "bin" / "ah").read_text())

    def test_the_next_build_becomes_current_and_the_previous_stays(self) -> None:
        self.assertEqual(self.run_script().returncode, 0)
        first = self.source.name
        self.source = self.make_package("bbbb-agent-harbor-cli-0.6.18")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(os.readlink(self.root / "current"), self.source.name)
        self.assertTrue((self.root / first / "bin" / ".ah-wrapped").exists(), "a running daemon may use it")
        # `current` was replaced by a rename, not followed into the first
        # copy (a plain `mv` onto a link to a directory moves into it), and
        # no temporary link is left behind.
        self.assertFalse((self.root / first / "current").exists(follow_symlinks=False))
        self.assertFalse((self.root / first / ".current").exists(follow_symlinks=False))
        self.assertEqual(
            sorted(p.name for p in self.root.iterdir()),
            sorted(["current", first, self.source.name]),
        )

    def test_refuses_a_source_outside_the_store(self) -> None:
        elsewhere = self.tmp / "elsewhere"
        shutil.copytree(self.source, elsewhere, symlinks=True)
        result = self.run_script("--source", str(elsewhere))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not a Nix store path", result.stderr)
        self.assertEqual(self.sign_calls(), [])
        self.assertFalse(self.root.exists())

    def test_refuses_a_link_into_a_store_subdirectory(self) -> None:
        # A link may resolve into the store and still not name a store path:
        # only the output itself is signed.
        nested = self.source / "lib" / "nested"
        nested.mkdir()
        shutil.copytree(self.source / "bin", nested / "bin")
        link = self.tmp / "result"
        link.symlink_to(nested)
        result = self.run_script("--source", str(link))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("not a Nix store path", result.stderr)
        self.assertEqual(self.sign_calls(), [])

    def test_no_secret_reaches_the_output_or_the_tools(self) -> None:
        result = self.run_script(APPLE_DEVELOPMENT_TEAM=TEAM, STUB_IDENTITIES=DEVID_IDENTITY_LINE)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn(SECRET, result.stdout + result.stderr)
        self.assertNotIn(SECRET, self.calls_path.read_text())


if __name__ == "__main__":
    unittest.main()
