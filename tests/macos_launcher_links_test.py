#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The macOS CLI launcher finds the bundled `ah` through symbolic links.

The Homebrew cask links `ah` to the app's `Contents/Resources/cli/ah-launcher`
(packaging/homebrew/agent-harbor.rb.cask), and the launcher finds the bundled
`cli/ah` from its own place. This test builds a stand-in app tree with an
empty activation store and starts electron-app/build-resources/ah-macos-launcher.sh
directly, through an absolute link, a relative link, a chain of links, a
relative link inside a linked folder, a link to the app folder and a bare
name on PATH, with each POSIX shell it finds, and also through the file's own
`#!` line. Each start must run the bundled stand-in `ah` with the arguments
it was given. A cycle of links must end with a refusal, and an activated
payload still comes first. It uses only the standard library and runs on
Linux and macOS.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LAUNCHER = ROOT / "electron-app" / "build-resources" / "ah-macos-launcher.sh"

BUNDLED = "stand-in bundled ah"
ACTIVATED = "stand-in activated ah"
TIMEOUT = 20


def shells() -> list[list[str]]:
    """Each distinct POSIX shell here: sh, dash, bash in POSIX mode, busybox sh."""
    found: list[list[str]] = []
    seen: set[str] = set()
    for name, args in (("sh", []), ("dash", []), ("bash", ["--posix"]), ("busybox", ["sh"])):
        path = shutil.which(name)
        if not path:
            continue
        real = os.path.realpath(path)
        key = real + " " + " ".join(args)
        if key in seen:
            continue
        seen.add(key)
        found.append([path, *args])
    return found


def stand_in(path: Path, says: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/bin/sh\nprintf '%s:' '{says}'\nprintf ' [%s]' \"$@\"\nprintf '\\n'\n")
    path.chmod(0o755)


class LauncherLinks(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="ah-launcher-links-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.resources = self.tmp / "Agent Harbor.app" / "Contents" / "Resources"
        self.launcher = self.resources / "cli" / "ah-launcher"
        self.launcher.parent.mkdir(parents=True)
        shutil.copyfile(LAUNCHER, self.launcher)
        self.launcher.chmod(0o755)
        stand_in(self.resources / "cli" / "ah", BUNDLED)
        self.store = self.tmp / "store"
        self.store.mkdir()
        self.bin = self.tmp / "opt" / "homebrew" / "bin"
        self.bin.mkdir(parents=True)
        self.shells = shells()
        self.assertTrue(self.shells, "no POSIX shell found")

    def run_launcher(self, shell: list[str], program: str, cwd: Path | None = None,
                     path: str | None = None) -> subprocess.CompletedProcess[str]:
        env = {
            "PATH": path if path is not None else os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.tmp / "home"),
            "AH_ACTIVATION_STORE": str(self.store),
        }
        return subprocess.run([*shell, program, "one", "two words"], cwd=cwd or self.tmp, env=env,
                              capture_output=True, text=True, timeout=TIMEOUT, check=False)

    def assert_bundled(self, program: str, cwd: Path | None = None, path: str | None = None,
                       exec_too: bool = True) -> None:
        # Each shell runs the file, and when exec_too the kernel starts it
        # through its own #! line, as the cask's link is started.
        starts = [(" ".join(shell), shell) for shell in self.shells]
        if exec_too:
            starts.append(("#!", []))
        for name, shell in starts:
            with self.subTest(shell=name, program=program):
                result = self.run_launcher(shell, program, cwd, path)
                self.assertEqual(
                    (result.returncode, result.stdout),
                    (0, f"{BUNDLED}: [one] [two words]\n"),
                    f"stderr: {result.stderr}",
                )

    def test_direct(self) -> None:
        self.assert_bundled(str(self.launcher))

    def test_direct_relative(self) -> None:
        self.assert_bundled("./ah-launcher", cwd=self.launcher.parent)

    def test_direct_bare_name_in_its_folder(self) -> None:
        # `sh ah-launcher` in its own folder runs this file, so the bundle is
        # this one even when another `ah-launcher` is on PATH.
        other = self.tmp / "Other.app" / "Contents" / "Resources" / "cli"
        other.mkdir(parents=True)
        shutil.copyfile(LAUNCHER, other / "ah-launcher")
        (other / "ah-launcher").chmod(0o755)
        stand_in(other / "ah", "another bundle ah")
        path = f"{other}{os.pathsep}{os.environ.get('PATH', '/usr/bin:/bin')}"
        self.assert_bundled("ah-launcher", cwd=self.launcher.parent, path=path, exec_too=False)

    def test_absolute_link(self) -> None:
        link = self.bin / "ah"
        link.symlink_to(self.launcher)
        self.assert_bundled(str(link))

    def test_relative_link(self) -> None:
        link = self.bin / "ah"
        link.symlink_to(os.path.relpath(self.launcher, self.bin))
        self.assert_bundled(str(link))

    def test_relative_link_started_relative(self) -> None:
        link = self.bin / "ah"
        link.symlink_to(os.path.relpath(self.launcher, self.bin))
        self.assert_bundled("bin/ah", cwd=self.bin.parent)

    def test_chain(self) -> None:
        # bin/ah -> (relative) ../libexec/ah -> (absolute) other/ah -> (relative) the launcher
        other = self.tmp / "other"
        other.mkdir()
        (other / "ah").symlink_to(os.path.relpath(self.launcher, other))
        libexec = self.bin.parent / "libexec"
        libexec.mkdir()
        (libexec / "ah").symlink_to(other / "ah")
        link = self.bin / "ah"
        link.symlink_to("../libexec/ah")
        self.assert_bundled(str(link))

    def test_relative_link_in_linked_folder(self) -> None:
        # alias -> phys/bin; phys/bin/ah -> ../lib/ah; phys/lib/ah -> (relative) the launcher.
        # The `..` of each target counts from the real folder, not from alias.
        phys = self.tmp / "phys"
        (phys / "bin").mkdir(parents=True)
        (phys / "lib").mkdir()
        (phys / "lib" / "ah").symlink_to(os.path.relpath(self.launcher, phys / "lib"))
        (phys / "bin" / "ah").symlink_to("../lib/ah")
        alias = self.tmp / "alias"
        alias.symlink_to(phys / "bin")
        self.assert_bundled(str(alias / "ah"))

    def test_directory_link(self) -> None:
        # A link to the app's folder: $0 itself is no link, its folder is.
        apps = self.tmp / "Applications"
        apps.mkdir()
        (apps / "Agent Harbor.app").symlink_to(self.resources.parent.parent)
        self.assert_bundled(str(apps / "Agent Harbor.app" / "Contents" / "Resources" / "cli" / "ah-launcher"))

    def test_bare_name_on_path(self) -> None:
        # A shell that runs `ah` from PATH gives the script a bare $0 in some
        # shells; dash and busybox do not search PATH for a script operand, so
        # the launcher is sourced with $0 set to the bare name instead.
        (self.bin / "ah").symlink_to(self.launcher)
        path = f"{self.bin}{os.pathsep}{os.environ.get('PATH', '/usr/bin:/bin')}"
        env = {"PATH": path, "HOME": str(self.tmp / "home"), "AH_ACTIVATION_STORE": str(self.store)}
        for shell in self.shells:
            with self.subTest(shell=" ".join(shell)):
                result = subprocess.run(
                    [*shell, "-c", 'launcher="$1"; shift; . "${launcher}"', "ah", str(self.launcher),
                     "one", "two words"],
                    cwd=self.tmp, env=env, capture_output=True, text=True, timeout=TIMEOUT, check=False)
                self.assertEqual((result.returncode, result.stdout),
                                 (0, f"{BUNDLED}: [one] [two words]\n"), result.stderr)

    def test_cycle_ends(self) -> None:
        # No shell opens a script through a cycle, so the launcher is sourced
        # with $0 set to the cycle: the walk must stop, not loop.
        (self.bin / "a").symlink_to("b")
        (self.bin / "b").symlink_to("a")
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": str(self.tmp / "home"),
               "AH_ACTIVATION_STORE": str(self.store)}
        for shell in self.shells:
            with self.subTest(shell=" ".join(shell)):
                result = subprocess.run([*shell, "-c", '. "$1"', str(self.bin / "a"), str(self.launcher)],
                                        cwd=self.tmp, env=env, capture_output=True, text=True,
                                        timeout=TIMEOUT, check=False)
                self.assertEqual(result.returncode, 127, result.stdout + result.stderr)
                self.assertIn("too many symbolic links", result.stderr)
                self.assertNotIn(BUNDLED, result.stdout)

    def test_activated_payload_first(self) -> None:
        stand_in(self.store / "current" / "bin" / "ah", ACTIVATED)
        link = self.bin / "ah"
        link.symlink_to(self.launcher)
        for shell in self.shells:
            with self.subTest(shell=" ".join(shell)):
                result = self.run_launcher(shell, str(link))
                self.assertEqual((result.returncode, result.stdout),
                                 (0, f"{ACTIVATED}: [one] [two words]\n"), result.stderr)

    def test_no_payload_fails(self) -> None:
        (self.resources / "cli" / "ah").unlink()
        link = self.bin / "ah"
        link.symlink_to(self.launcher)
        for shell in self.shells:
            with self.subTest(shell=" ".join(shell)):
                result = self.run_launcher(shell, str(link))
                self.assertEqual(result.returncode, 127)
                self.assertIn("no activated or bundled ah payload found", result.stderr)


if __name__ == "__main__":
    print("shells: " + ", ".join(" ".join(s) for s in shells()), file=sys.stderr)
    unittest.main()
