#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The nFPM packages that scripts/verify-electron-linux.sh mounts into a
container must be readable by a container user that is not the file owner.

Release dry run 45320467851 failed its container verify with
`E: Unsupported file /pkg/*.deb given on commandline`: the runner's umask is
077, so the staged directory (mktemp -d) and the copied packages were private,
a user-namespaced container root could not list them, and the glob stayed
literal. This runs the script's own `stage_nfpm_packages` under that umask. It
uses the real function and real files, no mocks; the container itself is not
started (the dry run is the only place that has the host's Docker setup).

Release dry run 45414257822 failed the same way, and showed that nothing in
the guest turned an unreadable /pkg into a clear error. The guest now installs
the files the host names (`staged_container_packages`) and refuses any it
cannot read; the four verify-*-install.sh guests refuse an unreadable
/pkg/components the same way instead of installing without the components.
Those guest checks are run here on the host as the current user. The only
stand-ins are `apt-get` and `dnf` on PATH, which fail loudly if reached: they
keep a run of the guest on a developer's machine from ever touching the host's
real package manager, and show that the check stops the guest before it does.
"""

import os
import re
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "verify-electron-linux.sh"


def stage_function() -> str:
    """The text of stage_nfpm_packages(), cut from the script so that sourcing
    the whole script (which runs the verification) is not needed."""
    match = re.search(r"^stage_nfpm_packages\(\) \{\n.*?^\}\n", SCRIPT.read_text(), re.S | re.M)
    assert match, "stage_nfpm_packages() not found in verify-electron-linux.sh"
    return match.group(0)


class StagedPackagesAreReadable(unittest.TestCase):
    def stage(self, fmt: str, names: list[str]) -> Path:
        source = Path(tempfile.mkdtemp(prefix="stage-src-"))
        for name in names:
            path = source / name
            path.write_bytes(b"package\n")
            path.chmod(0o600)  # what a umask-077 runner downloads
        workspace = Path(tempfile.mkdtemp(prefix="stage-ws-"))
        script = f'{stage_function()}\numask 077\nstage_nfpm_packages {fmt} "{source}"\n'
        out = subprocess.run(
            ["bash", "-c", script],
            check=True,
            capture_output=True,
            text=True,
            cwd=workspace,
        ).stdout.strip()
        self.addCleanup(subprocess.run, ["rm", "-rf", "--", str(workspace), str(source)])
        # The directory must be inside the working directory (the checkout in
        # CI), not in /tmp, where the Docker daemon may not see it.
        self.assertEqual(Path(out).parent.resolve(), workspace.resolve())
        return Path(out)

    def assert_world_readable(self, staged: Path, expected: int) -> None:
        self.assertTrue(stat.S_IMODE(staged.stat().st_mode) & stat.S_IROTH, "directory")
        self.assertTrue(stat.S_IMODE(staged.stat().st_mode) & stat.S_IXOTH, "directory search")
        files = sorted(staged.iterdir())
        self.assertEqual(len(files), expected)
        for f in files:
            self.assertTrue(f.stat().st_mode & stat.S_IROTH, f"{f.name} is not readable by others")

    def test_deb_directory_and_files_are_readable_by_other_users(self) -> None:
        names = [
            "agent-harbor_1.2.3-1_amd64.deb",
            "agent-harbor-fs_1.2.3-1_amd64.deb",
            "agent-harbor-ai-tools_1.2.3-1_amd64.deb",
            "agent-harbor-archive-keyring_1.2.3-1_all.deb",
        ]
        self.assert_world_readable(self.stage("deb", names), 4)

    def test_rpm_directory_and_files_are_readable_by_other_users(self) -> None:
        names = [
            "agent-harbor-1.2.3-1.x86_64.rpm",
            "agent-harbor-fs-1.2.3-1.x86_64.rpm",
            "agent-harbor-ai-tools-1.2.3-1.x86_64.rpm",
            "agent-harbor-archive-keyring-1.2.3-1.noarch.rpm",
        ]
        self.assert_world_readable(self.stage("rpm", names), 4)


def shell_variable(name: str) -> str:
    """The value of a top-level NAME='...' assignment in the script, whose
    closing quote stands alone on its line; bash evaluates the assignment, so
    the '"'"' sequences inside it come out as the guest sees them."""
    match = re.search(rf"^{name}='.*?^'$", SCRIPT.read_text(), re.S | re.M)
    assert match, f"{name} not found in verify-electron-linux.sh"
    return subprocess.run(
        ["bash", "-c", f'{match.group(0)}\nprintf %s "${name}"'],
        check=True,
        capture_output=True,
        text=True,
    ).stdout


def shell_function(name: str) -> str:
    match = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", SCRIPT.read_text(), re.S | re.M)
    assert match, f"{name}() not found in verify-electron-linux.sh"
    return match.group(0)


def fake_package_managers(test: unittest.TestCase) -> Path:
    """A directory holding apt-get and dnf that fail loudly (see the module
    docstring for why they stand in for the real ones)."""
    bin_dir = Path(tempfile.mkdtemp(prefix="fake-pm-"))
    test.addCleanup(subprocess.run, ["rm", "-rf", "--", str(bin_dir)])
    for tool in ("apt-get", "dnf"):
        path = bin_dir / tool
        path.write_text("#!/bin/sh\necho PACKAGE-MANAGER-REACHED >&2\nexit 99\n")
        path.chmod(0o755)
    return bin_dir


class GuestRefusesPackagesItCannotRead(unittest.TestCase):
    """NFPM_GUEST_SCRIPT stops with a clear message, before any package
    manager runs, when the packages it was given are missing or unreadable."""

    def run_guest(self, fmt: str, *packages: str) -> subprocess.CompletedProcess[str]:
        env = dict(os.environ, SKIP_LAUNCH="true")
        env["PATH"] = f"{fake_package_managers(self)}:{env.get('PATH', '')}"
        return subprocess.run(
            ["bash", "-c", shell_variable("NFPM_GUEST_SCRIPT"), "guest", fmt, *packages],
            capture_output=True,
            text=True,
            env=env,
        )

    def assert_refused(self, result: subprocess.CompletedProcess[str], needle: str) -> None:
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("PACKAGE-MANAGER-REACHED", result.stderr)
        self.assertIn("FAILED:", result.stderr)
        self.assertIn(needle, result.stderr)

    def test_an_unexpanded_glob_is_refused(self) -> None:
        for fmt in ("deb", "rpm"):
            with self.subTest(fmt=fmt):
                self.assert_refused(self.run_guest(fmt, f"/pkg/*.{fmt}"), "four staged packages")

    def test_no_packages_are_refused(self) -> None:
        self.assert_refused(self.run_guest("deb"), "four staged packages")

    def test_an_unreadable_package_is_refused(self) -> None:
        if os.geteuid() == 0:
            self.skipTest("root reads a mode 000 file")
        source = Path(tempfile.mkdtemp(prefix="guest-pkg-"))
        self.addCleanup(subprocess.run, ["rm", "-rf", "--", str(source)])
        names = []
        for name in ("agent-harbor_1.2.3-1_amd64.deb", "agent-harbor-fs_1.2.3-1_amd64.deb",
                     "agent-harbor-ai-tools_1.2.3-1_amd64.deb", "agent-harbor-archive-keyring_1.2.3-1_all.deb"):
            path = source / name
            path.write_bytes(b"package\n")
            names.append(str(path))
        Path(names[0]).chmod(0o000)
        self.assert_refused(self.run_guest("deb", *names), f"{names[0]} is not a file that uid")


class HostNamesTheStagedPackages(unittest.TestCase):
    """staged_container_packages() lists every staged file under /pkg, and
    refuses an empty staging directory instead of handing the guest nothing."""

    def run_function(self, directory: Path, fmt: str) -> subprocess.CompletedProcess[str]:
        script = f'{shell_function("staged_container_packages")}\nstaged_container_packages "{directory}" {fmt}\n'
        return subprocess.run(["bash", "-c", script], capture_output=True, text=True)

    def test_lists_each_staged_file(self) -> None:
        staged = Path(tempfile.mkdtemp(prefix="staged-"))
        self.addCleanup(subprocess.run, ["rm", "-rf", "--", str(staged)])
        names = ["agent-harbor-1.2.3-1.x86_64.rpm", "agent-harbor-fs-1.2.3-1.x86_64.rpm"]
        for name in names:
            (staged / name).write_bytes(b"package\n")
        result = self.run_function(staged, "rpm")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sorted(result.stdout.split()), sorted(f"/pkg/{n}" for n in names))

    def test_an_empty_directory_is_refused(self) -> None:
        staged = Path(tempfile.mkdtemp(prefix="staged-"))
        self.addCleanup(subprocess.run, ["rm", "-rf", "--", str(staged)])
        result = self.run_function(staged, "deb")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("no .deb package staged", result.stderr)

    def test_the_guest_is_given_the_named_packages(self) -> None:
        """The docker run of test_nfpm_package passes the listed packages, and
        no guest install command uses a /pkg glob."""
        self.assertIn('guest "$format" "${container_packages[@]}"', shell_function("test_nfpm_package"))
        self.assertNotRegex(shell_variable("NFPM_GUEST_SCRIPT"), r"(?m)^[^#\n]*install[^\n]*/pkg/\*")


COMPONENT_GUEST_SCRIPTS = [
    SCRIPT.parent / f"verify-{fmt}-install.sh" for fmt in ("deb", "rpm", "arch", "alpine")
]


def component_check(script: Path) -> str:
    """The guest's component loop, from `components=""` to its `done`."""
    match = re.search(r'^\s*components=""\n.*?^\s*done\n', script.read_text(), re.S | re.M)
    assert match, f"no component check in {script.name}"
    return match.group(0)


class ComponentGuestsRefuseUnreadableComponents(unittest.TestCase):
    """The combined-package guests of verify-{deb,rpm,arch,alpine}-install.sh
    collect /pkg/components/* and fail when a component is missing or
    unreadable, rather than silently installing agent-harbor without them."""

    def run_check(self, script: Path, components: Path) -> subprocess.CompletedProcess[str]:
        body = component_check(script).replace("/pkg/components", str(components))
        return subprocess.run(
            ["sh", "-c", f'set -eu\n{body}echo "COMPONENTS:$components"\n'],
            capture_output=True,
            text=True,
        )

    def components_dir(self, mode: int = 0o644) -> Path:
        directory = Path(tempfile.mkdtemp(prefix="components-"))
        # Cleanups run last-in first-out: restore the modes, then remove.
        self.addCleanup(subprocess.run, ["rm", "-rf", "--", str(directory)])
        self.addCleanup(subprocess.run, ["chmod", "-R", "u+rwx", "--", str(directory)])
        for name in ("agent-harbor-fs_1.2.3-1_amd64.deb", "agent-harbor-ai-tools_1.2.3-1_amd64.deb"):
            path = directory / name
            path.write_bytes(b"package\n")
            path.chmod(mode)
        return directory

    def test_readable_components_are_collected(self) -> None:
        directory = self.components_dir()
        for script in COMPONENT_GUEST_SCRIPTS:
            with self.subTest(script=script.name):
                result = self.run_check(script, directory)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(len(result.stdout.split(":", 1)[1].split()), 2, result.stdout)

    def test_an_empty_components_directory_is_refused(self) -> None:
        directory = Path(tempfile.mkdtemp(prefix="components-"))
        self.addCleanup(subprocess.run, ["rm", "-rf", "--", str(directory)])
        for script in COMPONENT_GUEST_SCRIPTS:
            with self.subTest(script=script.name):
                result = self.run_check(script, directory)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("FAILED: component package", result.stderr)

    def test_an_unlistable_components_directory_is_refused(self) -> None:
        if os.geteuid() == 0:
            self.skipTest("root lists a mode 000 directory")
        directory = self.components_dir()
        directory.chmod(0o000)
        for script in COMPONENT_GUEST_SCRIPTS:
            with self.subTest(script=script.name):
                result = self.run_check(script, directory)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("FAILED: component package", result.stderr)


if __name__ == "__main__":
    unittest.main()
