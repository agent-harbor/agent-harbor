#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The release's check of the nFPM packages it built (IS-M9, G2 to G5).

scripts/check_nfpm_packages.py runs in release.yml's build-linux on dist/,
after the packages are built and before they are uploaded. Before IS-M9 the
release checked no `oq`, no format parity, no upgrade hook and no build
channel in what it shipped
(issues/2026-11-19-the-release-never-checks-oq-in-the-packages-it-ships-and-never-installs-from-the-arch-and-alpine-repositories.org).

A dist/ of real nFPM packages, the configs in their formats (the three in
the four formats, agent-harbor-archive-keyring as .deb and .rpm,
agent-harbor-keyring as an Arch package and agent-harbor-keys as an .apk), named
as nFPM names them, must pass; each defect the check exists for, put into
that directory, must fail it and be named:

- a package missing in one format, or present twice;
- a package other than the three, such as the retired agent-harbor-cli
  (BPP-M2p, PKG-AREQ10);
- two packages that install the same path (BPP-M2p: agent-harbor carrying
  agent-harbor-fs's files again);
- agent-harbor without the Electron app's launcher (BPP-M2p);
- the .apk of agent-harbor without /usr/bin/oq (format parity, oq on PATH);
- the Arch agent-harbor package without post_upgrade() (the G2 defect);
- an `ah` payload whose `--version` reports the dev channel, under
  --ah-channel release (the dev-channel defect);
- under --electron-libraries, an Electron executable that links a library
  the package does not depend on (ElectronLibrariesCheckTest, BPP-M2p);
- an Electron tree whose CLI in resources/cli/ is a copy rather than a link
  to the payload's bin/, or a link to anything else (ElectronCliLinksCheckTest,
  BPP-M2p size follow-up);
- under --stripped-ah, an `ah` payload that still has its symbol table
  (StrippedAhCheckTest, BPP-M2p size follow-up);
- a keyring package in a format it is not built in, or carrying other keys
  than packaging/keys/ (OpenPGP) or the Alpine keys directory: the release's
  packaging/keys/apk/, which holds no key yet, so the release refuses any
  agent-harbor-keys until the production key is there (specs/Packaging.md §
  "Signed Arch and Alpine repositories"). The tests' agent-harbor-keys
  carries the stand-in key of tests/fixtures/apk-keys/, which they pass as
  --apk-keys-dir.

The script is run as release.yml runs it, a subprocess with exit status.

Mock justification: the payloads are tests/lib/nfpm_packages.py's stand-ins;
the payload `ah` is a script that prints a version line, because the real
one needs the multi-hour Nix build. The check reads the package files, which
are real nFPM output from the real configs.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "lib"))
from nfpm_packages import (APK_FIXTURE_KEYS, CONFIGS, ELECTRON_CLI, FORMATS, PACKAGERS, ROOT, build,  # noqa: E402
                           config_text, require_tools, stage)

import check_nfpm_packages  # noqa: E402  (tests/lib/nfpm_packages.py puts scripts/ on the path)
from gnupg_tools import tool  # noqa: E402

SCRIPT = ROOT / "scripts/check_nfpm_packages.py"
SUFFIX = {"deb": ".deb", "rpm": ".rpm", "apk": ".apk", "archlinux": ".pkg.tar.zst"}


def packager_suffix(packager: str, file_name: str) -> bool:
    return file_name.endswith(SUFFIX[packager])


def version_ah(channel: str) -> str:
    suffix = "-dev" if channel == "dev" else ""
    identity = "channel dev, checkout 0123456789ab" if channel == "dev" else "channel release"
    return f"#!/bin/sh\necho 'ah 0.6.17{suffix} (2026-11-20, {identity})'\n"


class ReleasePackageCheckTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm", "rpm2cpio")
        cls.work = Path(tempfile.mkdtemp(prefix="check-nfpm-packages-"))
        cls.release = stage(cls.work / "release-stage", ah_script=version_ah("release"))
        cls.dev = stage(cls.work / "dev-stage", ah_script=version_ah("dev"))
        cls.dist = cls.work / "dist"
        cls.dist.mkdir()
        for name in CONFIGS:
            for packager in FORMATS[name]:
                package = build(config_text(name, cls.release), packager, cls.work / "build" / name / packager)
                shutil.copy2(package, cls.dist / package.name)

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def check(self, dist: Path, *options: str, apk_keys: Path = APK_FIXTURE_KEYS) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(SCRIPT), "--apk-keys-dir", str(apk_keys), *options,
                               str(dist)], capture_output=True, text=True, cwd=ROOT)

    def variant(self, label: str, name: str, packager: str, text: str) -> Path:
        """A copy of dist/ whose <name> <packager> package is built from `text`."""
        dist = self.work / f"dist-{label}"
        shutil.copytree(self.dist, dist)
        (original,) = [path for path in dist.iterdir() if path.name.startswith(f"{name}_" if packager in ("deb", "apk")
                                                                                 else f"{name}-0")
                       and path.name.endswith({"deb": ".deb", "rpm": ".rpm", "apk": ".apk",
                                               "archlinux": ".pkg.tar.zst"}[packager])]
        original.unlink()
        package = build(text, packager, self.work / "build" / label)
        shutil.copy2(package, dist / package.name)
        return dist

    def test_the_built_packages_pass(self) -> None:
        self.assertEqual(len(list(self.dist.iterdir())), 16,
                         "vacuity guard: 3 packages x 4 formats + the keyring packages (2 + 1 + 1)")
        result = self.check(self.dist, "--ah-channel", "release")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("each in its formats", result.stdout)

    def test_a_keyring_package_in_arch_or_apk_is_refused(self) -> None:
        dist = self.work / "dist-keyring-apk"
        shutil.copytree(self.dist, dist)
        package = build(config_text("agent-harbor-archive-keyring", self.release), "apk",
                        self.work / "build" / "keyring-apk")
        shutil.copy2(package, dist / package.name)
        result = self.check(dist)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"{package.name}: not a package of packaging/nfpm", result.stderr)

    def test_a_keyring_package_with_another_key_is_refused(self) -> None:
        # The keyring package built from another keys directory: a key the
        # repository does not trust.
        other_keys = self.work / "other-keys"
        other_keys.mkdir()
        gnupg = self.work / "other-gnupg"
        gnupg.mkdir(mode=0o700)
        gpg = [tool("gpg"), "--homedir", str(gnupg), "--batch", "--quiet"]
        subprocess.run([*gpg, "--passphrase", "", "--quick-gen-key", "other <other@test.invalid>", "ed25519", "sign",
                        "1d"], check=True, capture_output=True)
        listing = subprocess.run([*gpg, "--with-colons", "--list-keys"], check=True, capture_output=True,
                                 text=True).stdout
        fpr = next(line.split(":")[9] for line in listing.splitlines() if line.startswith("fpr:"))
        (other_keys / f"{fpr}.asc").write_bytes(subprocess.run([*gpg, "--armor", "--export", fpr], check=True,
                                                               capture_output=True).stdout)
        subprocess.run([tool("gpgconf"), "--homedir", str(gnupg), "--kill", "gpg-agent"], capture_output=True)
        variables = dict(self.release)
        check_nfpm_packages.archive_keyring.build(other_keys, self.work / "other-keyring")
        variables["KEYRING_DIR"] = str(self.work / "other-keyring")
        dist = self.variant("keyring-other-key", "agent-harbor-archive-keyring", "deb",
                            config_text("agent-harbor-archive-keyring", variables))
        result = self.check(dist)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertRegex(result.stderr, r"agent-harbor-archive-keyring_[^ ]*\.deb: usr/share/keyrings/"
                                        r"agent-harbor-archive-keyring\.pgp is not the keyring of")
        self.assertNotIn(".rpm:", result.stderr, "only the changed package is named")

    def test_the_arch_and_apk_keyring_packages_in_another_format_are_refused(self) -> None:
        for name, packager in (("agent-harbor-keyring", "deb"), ("agent-harbor-keys", "archlinux")):
            with self.subTest(name=name):
                dist = self.work / f"dist-{name}-{packager}"
                shutil.copytree(self.dist, dist)
                package = build(config_text(name, self.release), packager, self.work / "build" / f"{name}-{packager}")
                shutil.copy2(package, dist / package.name)
                result = self.check(dist)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(f"{package.name}: not a package of packaging/nfpm", result.stderr)

    def test_the_arch_keyring_package_with_another_key_is_refused(self) -> None:
        # The same keyring files built from a keys directory of another key.
        other_keys = self.work / "pacman-other-keys"
        other_keys.mkdir()
        gnupg = self.work / "pacman-other-gnupg"
        gnupg.mkdir(mode=0o700)
        gpg = [tool("gpg"), "--homedir", str(gnupg), "--batch", "--quiet"]
        subprocess.run([*gpg, "--passphrase", "", "--quick-gen-key", "other <other@test.invalid>", "ed25519", "sign",
                        "1d"], check=True, capture_output=True)
        listing = subprocess.run([*gpg, "--with-colons", "--list-keys"], check=True, capture_output=True,
                                 text=True).stdout
        fpr = next(line.split(":")[9] for line in listing.splitlines() if line.startswith("fpr:"))
        (other_keys / f"{fpr}.asc").write_bytes(subprocess.run([*gpg, "--armor", "--export", fpr], check=True,
                                                               capture_output=True).stdout)
        subprocess.run([tool("gpgconf"), "--homedir", str(gnupg), "--kill", "gpg-agent"], capture_output=True)
        variables = dict(self.release)
        check_nfpm_packages.archive_keyring.build_pacman(other_keys, self.work / "pacman-other-keyring")
        variables["KEYRING_DIR"] = str(self.work / "pacman-other-keyring")
        dist = self.variant("pacman-keyring-other-key", "agent-harbor-keyring", "archlinux",
                            config_text("agent-harbor-keyring", variables))
        result = self.check(dist)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("usr/share/pacman/keyrings/agent-harbor.gpg is not the file built from", result.stderr)
        self.assertIn("usr/share/pacman/keyrings/agent-harbor-trusted is not the file built from", result.stderr)

    def test_the_apk_keys_package_must_carry_the_release_keys(self) -> None:
        # The release's own directory holds no key yet: an agent-harbor-keys
        # of any key is refused, and the reason names the directory.
        result = self.check(self.dist, apk_keys=ROOT / "packaging/keys/apk")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("agent-harbor-keys: ", result.stderr)
        self.assertIn("holds no key", result.stderr)
        # Another key than the directory's.
        other = self.work / "apk-other-keys"
        other.mkdir()
        fixture = next(APK_FIXTURE_KEYS.glob("*.rsa.pub"))
        (other / "someone-else@test.invalid-1.rsa.pub").write_bytes(fixture.read_bytes())
        result = self.check(self.dist, apk_keys=other)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("etc/apk/keys/someone-else@test.invalid-1.rsa.pub", result.stderr)

    def test_a_missing_or_doubled_format_is_refused(self) -> None:
        dist = self.work / "dist-missing"
        shutil.copytree(self.dist, dist)
        (rpm,) = dist.glob("agent-harbor-fs-0*.rpm")
        rpm.unlink()
        shutil.copy2(next(dist.glob("agent-harbor_0*.deb")), dist / "agent-harbor_0.6.16-1_amd64.deb")
        result = self.check(dist)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("agent-harbor-fs: expected one rpm package", result.stderr)
        self.assertIn("agent-harbor: expected one deb package", result.stderr)

    def test_the_retired_cli_package_is_refused(self) -> None:
        dist = self.work / "dist-cli"
        shutil.copytree(self.dist, dist)
        shutil.copy2(next(dist.glob("agent-harbor-fs_0*.deb")), dist / "agent-harbor-cli_0.6.17-1_amd64.deb")
        result = self.check(dist)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("agent-harbor-cli_0.6.17-1_amd64.deb: not a package of packaging/nfpm", result.stderr)

    def test_a_path_in_two_packages_is_refused(self) -> None:
        # agent-harbor carrying agent-harbor-fs's launcher again, in every
        # format so that parity holds and only the overlap is wrong.
        text = config_text("agent-harbor", self.release)
        launcher = str(ROOT / "packaging/nfpm/launchers/agent-harbor-launcher")
        entry = (f"  - src: {launcher}\n    dst: /usr/bin/agentharborfs-fuse\n    file_info:\n      mode: 0755\n"
                 f"  - src: {self.release['BINDIR']}/agentharborfs-fuse\n"
                 "    dst: /usr/lib/agent-harbor/pkg/0.6.17/bin/agentharborfs-fuse\n"
                 "    file_info:\n      mode: 0755\n")
        text = text.replace("\ncontents:\n", "\ncontents:\n" + entry, 1)
        dist = self.work / "dist-overlap"
        shutil.copytree(self.dist, dist)
        for packager in PACKAGERS:
            for path in [p for p in dist.iterdir() if p.name.startswith(("agent-harbor_", "agent-harbor-0"))
                         and packager_suffix(packager, p.name)]:
                path.unlink()
            package = build(text, packager, self.work / "build-overlap" / packager)
            shutil.copy2(package, dist / package.name)
        result = self.check(dist)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("usr/bin/agentharborfs-fuse is in agent-harbor and agent-harbor-fs", result.stderr)

    def test_agent_harbor_without_the_electron_app_is_refused(self) -> None:
        stage_dir = self.work / "no-electron-stage"
        variables = stage(stage_dir, ah_script=version_ah("release"))
        (Path(variables["ELECTRON_DIR"]) / "agent-harbor-gui").unlink()
        (Path(variables["ELECTRON_DIR"]) / "README").write_text("stand-in\n")
        dist = self.variant("no-electron", "agent-harbor", "deb", config_text("agent-harbor", variables))
        result = self.check(dist)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("agent-harbor deb: no opt/agent-harbor/electron/agent-harbor-gui", result.stderr)

    def test_an_apk_without_oq_is_refused(self) -> None:
        text = config_text("agent-harbor", self.release)
        entries = re.findall(r"^  - src: .*\n(?:    .*\n)+", text, re.M)
        kept = "".join("  " + line + "\n" for entry in entries if "dst: /usr/bin/oq\n" not in entry
                       for line in entry.splitlines())
        text = text.replace("\n  apk:\n", f"\n  apk:\n    contents:\n{kept}", 1)
        result = self.check(self.variant("no-apk-oq", "agent-harbor", "apk", text))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("agent-harbor apk: no usr/bin/oq with its payload", result.stderr)
        self.assertIn("usr/bin/oq is only in the deb package of the pair apk/deb", result.stderr)

    def test_an_arch_package_without_post_upgrade_is_refused(self) -> None:
        text = config_text("agent-harbor", self.release)
        hook = "  scripts:\n    postupgrade: " + str(ROOT / "packaging/nfpm/scripts/postinstall.sh") + "\n"
        self.assertEqual(text.count(hook), 2, "vacuity guard: the Arch and apk upgrade hooks")
        text = text.replace(hook, "", 1)
        result = self.check(self.variant("no-post-upgrade", "agent-harbor", "archlinux", text))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertRegex(result.stderr, r"agent-harbor-0[^ ]*\.pkg\.tar\.zst: has post_install but no post_upgrade")

    def test_a_dev_channel_ah_is_refused_for_a_release(self) -> None:
        dist = self.variant("dev-ah", "agent-harbor", "deb", config_text("agent-harbor", self.dev))
        self.assertEqual(self.check(dist).returncode, 0, "without --ah-channel the channel is not checked")
        result = self.check(dist, "--ah-channel", "release")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("reports 'ah 0.6.17-dev (2026-11-20, channel dev, checkout 0123456789ab)'", result.stderr)
        self.assertIn("not channel release", result.stderr)




class ElectronCliLinksCheckTest(unittest.TestCase):
    """The app's CLI in the nFPM package is a link to the payload's bin/ (BPP-M2p size follow-up).

    electron-builder's tree carries ah, ah-fs-snapshots-daemon, llm-api-proxy,
    oq and ah-mcp-connector in resources/cli/, and the agent-harbor payload
    carries the same binaries in bin/: in v0.6.17 the second copy was 304 MB
    of a 500 MB payload. scripts/stage-nfpm-electron-tree.sh makes each copy a
    relative link to ../../../../../bin/<name>, and check_nfpm_packages.py
    refuses an agent-harbor whose app carries a payload binary as a regular
    file, or links it anywhere but to that payload.

    Mock justification: the payloads and the app are tests/lib/nfpm_packages.py's
    stand-in files; the packages are real nFPM output of the real config, and
    the links are made by the real staging script.
    """

    PAYLOAD = "usr/lib/agent-harbor/pkg/0.6.17/"
    CLI = PAYLOAD + "opt/agent-harbor/electron/resources/cli/"

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm", "rpm2cpio")
        cls.work = Path(tempfile.mkdtemp(prefix="check-electron-cli-links-"))

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def packages(self, label: str, change=None) -> dict[str, Path]:
        """agent-harbor in the four formats; `change(electron_dir)` edits the staged app first."""
        variables = stage(self.work / f"stage-{label}", ah_script=version_ah("release"))
        if change is not None:
            change(Path(variables["ELECTRON_DIR"]), Path(variables["BINDIR"]))
        return {packager: build(config_text("agent-harbor", variables), packager, self.work / "build" / label / packager)
                for packager in PACKAGERS}

    def problems(self, packages: dict[str, Path]) -> dict[str, list[str]]:
        return {packager: check_nfpm_packages.electron_cli_link_problems(
                    package, check_nfpm_packages.files(packager, package),
                    check_nfpm_packages.link_targets(packager, package))
                for packager, package in packages.items()}

    def test_the_staged_links_pass_in_every_format(self) -> None:
        packages = self.packages("linked")
        for packager, package in packages.items():
            with self.subTest(packager=packager):
                # Vacuity guard: every payload copy is a link, read back with its target.
                targets = check_nfpm_packages.link_targets(packager, package)
                for name in ELECTRON_CLI:
                    self.assertEqual(targets.get(self.CLI + name), f"../../../../../bin/{name}", sorted(targets))
                # ah-background has no bin/ payload: it stays a file.
                self.assertNotIn(self.CLI + "ah-background", targets)
                self.assertEqual(self.problems({packager: package})[packager], [])

    def test_a_copy_of_the_cli_is_refused(self) -> None:
        def copy_back(electron: Path, bindir: Path) -> None:
            for name in ("ah", "oq"):
                (electron / "resources/cli" / name).unlink()
                shutil.copy2(bindir / name, electron / "resources/cli" / name)

        for packager, problems in self.problems(self.packages("copied", copy_back)).items():
            with self.subTest(packager=packager):
                self.assertEqual(len(problems), 2, problems)
                self.assertIn(f"{self.CLI}ah is a regular file, not a link to {self.PAYLOAD}bin/ah", problems[0])
                self.assertIn(f"{self.CLI}oq is a regular file", problems[1])

    def test_a_link_to_anything_but_the_payload_is_refused(self) -> None:
        def relink(electron: Path, _bindir: Path) -> None:
            (electron / "resources/cli/ah").unlink()
            (electron / "resources/cli/ah").symlink_to("ah-background")
            (electron / "resources/cli/llm-api-proxy").unlink()
            (electron / "resources/cli/llm-api-proxy").symlink_to("/usr/lib/agent-harbor/pkg/0.6.17/bin/llm-api-proxy")

        for packager, problems in self.problems(self.packages("relinked", relink)).items():
            with self.subTest(packager=packager):
                self.assertEqual(len(problems), 2, problems)
                self.assertIn(f"{self.CLI}ah links to ah-background, which resolves to {self.CLI}ah-background, "
                              f"not {self.PAYLOAD}bin/ah", problems[0])
                self.assertIn(f"{self.CLI}llm-api-proxy links to /usr/lib/agent-harbor/pkg/0.6.17/bin/llm-api-proxy, "
                              "an absolute path", problems[1])

    def test_an_app_without_its_cli_is_refused(self) -> None:
        def remove_ah(electron: Path, _bindir: Path) -> None:
            (electron / "resources/cli/ah").unlink()

        problems = self.problems(self.packages("no-cli-ah", remove_ah))
        for packager in PACKAGERS:
            with self.subTest(packager=packager):
                self.assertEqual(problems[packager],
                                 [f"{self.packages_name(packager)}: the Electron app has no {self.CLI}ah"])

    def packages_name(self, packager: str) -> str:
        return {"deb": "agent-harbor_0.6.17-1_amd64.deb", "rpm": "agent-harbor-0.6.17-1.x86_64.rpm",
                "archlinux": "agent-harbor-0.6.17-1-x86_64.pkg.tar.zst",
                "apk": "agent-harbor_0.6.17-r1_x86_64.apk"}[packager]

    def test_the_release_check_runs_it(self) -> None:
        def copy_back(electron: Path, bindir: Path) -> None:
            (electron / "resources/cli/ah").unlink()
            shutil.copy2(bindir / "ah", electron / "resources/cli/ah")

        dist = self.work / "dist-copied"
        dist.mkdir()
        variables = stage(self.work / "stage-dist", ah_script=version_ah("release"))
        copy_back(Path(variables["ELECTRON_DIR"]), Path(variables["BINDIR"]))
        for name in CONFIGS:
            for packager in FORMATS[name]:
                package = build(config_text(name, variables), packager, self.work / "build" / "dist" / name / packager)
                shutil.copy2(package, dist / package.name)
        result = subprocess.run([sys.executable, "-I", str(SCRIPT), "--apk-keys-dir", str(APK_FIXTURE_KEYS), str(dist)],
                                capture_output=True, text=True, cwd=ROOT)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertEqual(result.stderr.count(f"{self.CLI}ah is a regular file"), 4, result.stderr)


class StrippedAhCheckTest(unittest.TestCase):
    """--stripped-ah: the packaged `ah` has no symbol table (BPP-M2p size follow-up).

    v0.6.17's `ah` was 251 MB, 26 MB of it .symtab and .strtab, which nothing
    reads at run time (Rust's release profile writes no DWARF, so the symbol
    table is all a strip removes). nix/packages.nix strips the ah-portable
    outputs, and the release refuses a package whose `ah` still has one.

    Mock justification: `ah` is a real ELF program built by the dev shell's C
    compiler (and a copy stripped by its `strip`), not the 225 MB Rust binary,
    which needs the multi-hour Nix build; the check reads the section header
    table, which every ELF linker writes the same way. It prints the release
    channel line the real one does, so the --ah-channel check passes on it.
    """

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm", "rpm2cpio", "cc", "strip")
        cls.work = Path(tempfile.mkdtemp(prefix="check-stripped-ah-"))
        source = cls.work / "ah.c"
        source.write_text('#include <stdio.h>\nint main(void) { puts("ah 0.6.17 (2026-11-20, channel release)");'
                          " return 0; }\n")
        cls.unstripped = cls.work / "ah-unstripped"
        subprocess.run(["cc", "-O1", "-o", str(cls.unstripped), str(source)], check=True, capture_output=True)
        cls.stripped = cls.work / "ah-stripped"
        shutil.copy2(cls.unstripped, cls.stripped)
        subprocess.run(["strip", "--strip-all", str(cls.stripped)], check=True, capture_output=True)
        cls.dists = {label: cls.dist(label, binary) for label, binary in
                     (("stripped", cls.stripped), ("unstripped", cls.unstripped))}

    @classmethod
    def dist(cls, label: str, ah: Path) -> Path:
        variables = stage(cls.work / f"stage-{label}")
        shutil.copy2(ah, Path(variables["BINDIR"]) / "ah")
        dist = cls.work / f"dist-{label}"
        dist.mkdir()
        for name in CONFIGS:
            for packager in FORMATS[name]:
                package = build(config_text(name, variables), packager, cls.work / "build" / label / name / packager)
                shutil.copy2(package, dist / package.name)
        return dist

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def check(self, dist: Path, *options: str, apk_keys: Path = APK_FIXTURE_KEYS) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(SCRIPT), "--apk-keys-dir", str(apk_keys), *options,
                               str(dist)], capture_output=True, text=True, cwd=ROOT)

    def test_the_section_reader_sees_the_symbol_table(self) -> None:
        # Vacuity guard: the compiler's output has a symbol table, the stripped copy none.
        self.assertIn(".symtab", check_nfpm_packages.elf_section_names(self.unstripped.read_bytes()))
        self.assertIn(".text", check_nfpm_packages.elf_section_names(self.stripped.read_bytes()))
        self.assertNotIn(".symtab", check_nfpm_packages.elf_section_names(self.stripped.read_bytes()))
        self.assertLess(self.stripped.stat().st_size, self.unstripped.stat().st_size)

    def test_a_stripped_ah_passes(self) -> None:
        result = self.check(self.dists["stripped"], "--stripped-ah", "--ah-channel", "release")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("ah stripped", result.stdout)

    def test_an_unstripped_ah_is_refused(self) -> None:
        self.assertEqual(self.check(self.dists["unstripped"]).returncode, 0,
                         "without --stripped-ah the symbol table is not checked")
        result = self.check(self.dists["unstripped"], "--stripped-ah")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("usr/lib/agent-harbor/pkg/0.6.17/bin/ah is not stripped: it has .strtab, .symtab", result.stderr)

    def test_a_stand_in_that_is_not_elf_is_refused_under_the_option(self) -> None:
        dist = self.dist("script", self.work / "ah.c")
        result = self.check(dist, "--stripped-ah")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("bin/ah: not an ELF file", result.stderr)


class ElectronLibrariesCheckTest(unittest.TestCase):
    """--electron-libraries: the real Electron executable's NEEDED list against the declared dependencies.

    BPP-M2p (specs/Packaging.md § System Dependencies): the libraries the
    bundled Electron links are hard dependencies of agent-harbor, so the app
    can start wherever the package installs. The release reads them from the
    executable it ships, so an Electron upgrade that links a new library fails
    the release instead of producing a package whose app does not start.

    Mock justification: the Electron executable is a real ELF program, linked
    by the dev shell's C compiler against stub shared libraries carrying the
    sonames of ELECTRON_LIBRARIES (and a bundled libffmpeg.so beside it, as
    Electron has), because the real executable is 180 MB and its libraries
    are not on the build host. The NEEDED entries the check reads are the
    linker's own output.
    """

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm", "rpm2cpio", "cc")
        cls.work = Path(tempfile.mkdtemp(prefix="check-electron-libraries-"))
        cls.guard = check_nfpm_packages
        cls.packages = {}
        cls.extra = {}
        for label, sonames in (("declared", list(cls.guard.ELECTRON_LIBRARIES)),
                               ("new-library", list(cls.guard.ELECTRON_LIBRARIES) + ["libnewthing.so.1"])):
            variables = stage(cls.work / f"stage-{label}", ah_script=version_ah("release"))
            cls.build_electron(Path(variables["ELECTRON_DIR"]), sonames)
            cls.packages[label] = {packager: build(config_text("agent-harbor", variables), packager,
                                                   cls.work / "build" / label / packager)
                                   for packager in ("deb", "rpm", "archlinux", "apk")}
            cls.extra[label] = variables
        # The RPM with one Electron library left out of its dependencies.
        text = config_text("agent-harbor", cls.extra["declared"])
        dropped = text.replace("      - libgtk-3.so.0()(64bit)\n", "")
        assert dropped != text
        cls.packages["undeclared"] = {"rpm": build(dropped, "rpm", cls.work / "build" / "undeclared" / "rpm")}

    @classmethod
    def build_electron(cls, electron: Path, sonames: list[str]) -> None:
        stubs = cls.work / f"stubs-{len(sonames)}"
        stubs.mkdir(exist_ok=True)
        (stubs / "empty.c").write_text("void agent_harbor_stub(void) {}\n")
        for soname in sonames + ["libffmpeg.so"]:
            subprocess.run(["cc", "-shared", "-fPIC", f"-Wl,-soname,{soname}", "-o", str(stubs / soname),
                            str(stubs / "empty.c")], check=True, capture_output=True)
        (stubs / "main.c").write_text("int main(void) { return 0; }\n")
        subprocess.run(["cc", "-o", str(electron / "agent-harbor-gui.bin"), str(stubs / "main.c"),
                        "-Wl,--no-as-needed", *[str(stubs / soname) for soname in sonames + ["libffmpeg.so"]]],
                       check=True, capture_output=True)
        shutil.copy2(stubs / "libffmpeg.so", electron / "libffmpeg.so")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def problems(self, label: str, packager: str) -> list[str]:
        package = self.packages[label][packager]
        return self.guard.electron_library_problems(packager, package, self.guard.files(packager, package))

    def test_the_executable_s_needed_list_is_read(self) -> None:
        # Vacuity guard: the reader sees every linked library, glibc's too.
        package = self.packages["declared"]["deb"]
        listing = self.guard.files("deb", package)
        (path,) = [p for p in listing if p.endswith("/opt/agent-harbor/electron/agent-harbor-gui.bin")]
        needed = self.guard.elf_needed(self.guard.member("deb", package, path))
        self.assertLessEqual(set(self.guard.ELECTRON_LIBRARIES) | {"libffmpeg.so"}, set(needed))
        self.assertIn("libc.so.6", needed)

    def test_the_declared_libraries_pass_in_every_format(self) -> None:
        for packager in ("deb", "rpm", "archlinux", "apk"):
            with self.subTest(packager=packager):
                self.assertEqual(self.problems("declared", packager), [])

    def test_a_library_electron_newly_links_is_refused(self) -> None:
        for packager in ("deb", "rpm", "archlinux"):
            with self.subTest(packager=packager):
                problems = self.problems("new-library", packager)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn("links libnewthing.so.1, which ELECTRON_LIBRARIES does not name", problems[0])

    def test_a_library_left_out_of_the_dependencies_is_refused(self) -> None:
        problems = self.problems("undeclared", "rpm")
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("links libgtk-3.so.0, but the package does not depend on libgtk-3.so.0()(64bit)", problems[0])

    def test_a_stand_in_that_is_not_elf_is_refused_under_the_option(self) -> None:
        # The release passes --electron-libraries; a package whose Electron
        # executable cannot be read fails rather than skipping the check.
        dist = self.work / "dist-stand-in"
        dist.mkdir()
        variables = stage(self.work / "stage-stand-in", ah_script=version_ah("release"))
        for name in CONFIGS:
            for packager in FORMATS[name]:
                package = build(config_text(name, variables), packager, self.work / "build" / "stand-in" / name / packager)
                shutil.copy2(package, dist / package.name)
        result = subprocess.run([sys.executable, "-I", str(SCRIPT), "--apk-keys-dir", str(APK_FIXTURE_KEYS), "--electron-libraries",
                                 str(dist)],
                                capture_output=True, text=True, cwd=ROOT)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("agent-harbor-gui: not an ELF file", result.stderr)
        # Without the option the stand-in set passes (the other tests' packages).
        result = subprocess.run([sys.executable, "-I", str(SCRIPT), "--apk-keys-dir", str(APK_FIXTURE_KEYS), str(dist)],
                                capture_output=True, text=True, cwd=ROOT)
        self.assertEqual(result.returncode, 0, result.stderr)


class ElectronLocalesCheckTest(unittest.TestCase):
    """The Electron tree keeps only electronLanguages' locales (BPP-M2p size follow-up).

    electron-builder.yml's electronLanguages keeps en-US alone (the UI is
    English only), which leaves 54 of Electron 44's 55 Chromium locale files
    out of every Linux tree (about 14 MB of v0.6.17's linux-unpacked).
    check_nfpm_packages.py refuses an agent-harbor whose Electron tree carries
    another. Mock justification: the locale files are stand-in files under
    Electron's names; only their names are checked.
    """

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm")
        cls.work = Path(tempfile.mkdtemp(prefix="check-electron-locales-"))

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def package(self, label: str, locales: tuple[str, ...]) -> tuple[Path, dict[str, str]]:
        variables = stage(self.work / f"stage-{label}", ah_script=version_ah("release"))
        (Path(variables["ELECTRON_DIR"]) / "locales").mkdir()
        for locale in locales:
            (Path(variables["ELECTRON_DIR"]) / "locales" / f"{locale}.pak").write_text("stand-in\n")
        package = build(config_text("agent-harbor", variables), "deb", self.work / "build" / label)
        return package, check_nfpm_packages.files("deb", package)

    def test_electron_builder_keeps_only_en_us(self) -> None:
        self.assertEqual(check_nfpm_packages.electron_languages(ROOT), {"en-US"})

    def test_only_the_kept_locale_passes(self) -> None:
        package, listing = self.package("kept", ("en-US",))
        self.assertEqual(check_nfpm_packages.locale_problems(package, listing, {"en-US"}), [])

    def test_another_locale_is_refused(self) -> None:
        package, listing = self.package("extra", ("en-US", "de", "zh-CN"))
        (problem,) = check_nfpm_packages.locale_problems(package, listing, {"en-US"})
        self.assertIn("locales electron-builder.yml's electronLanguages does not keep: de, zh-CN", problem)


class ElectronModesCheckTest(unittest.TestCase):
    """The Electron app's files must be readable by an ordinary user.

    nFPM packages a tree with its source's modes, and the unpacked app arrives
    with `resources/app.asar` at 0600. Only root can open that, so the app,
    started by anyone else, exits with status 1 (release dry run 45219458527,
    "Verify Linux packages in containers": FILE_ERROR_ACCESS_DENIED opening
    app.asar). check_nfpm_packages.py refuses such a package; the staging in
    scripts/build-lightweight-packages.sh makes the tree readable first.

    No mocks and no packaging tools: electron_mode_problems reads the mode
    strings files() returns (`ls -l` layout, `l` for a link), so the test hands
    it those strings for the paths of the real layout.
    """

    ROOT_OF_APP = "usr/lib/agent-harbor/pkg/0.6.17/opt/agent-harbor/electron/"
    PACKAGE = Path("agent-harbor_0.6.17_amd64.deb")

    def problems(self, listing: dict[str, str]) -> list[str]:
        return check_nfpm_packages.electron_mode_problems(self.PACKAGE, listing)

    def test_a_readable_tree_passes(self) -> None:
        listing = {
            f"{self.ROOT_OF_APP}agent-harbor-gui": "-rwxr-xr-x",
            f"{self.ROOT_OF_APP}resources/app.asar": "-rw-r--r--",
            f"{self.ROOT_OF_APP}resources/icudtl.dat": "-r--r--r--",
        }
        self.assertEqual(self.problems(listing), [])

    def test_an_owner_only_app_asar_is_refused_and_named(self) -> None:
        listing = {
            f"{self.ROOT_OF_APP}agent-harbor-gui": "-rwxr-xr-x",
            f"{self.ROOT_OF_APP}resources/app.asar": "-rw-------",
        }
        (problem,) = self.problems(listing)
        self.assertIn("1 Electron file(s) are not readable by other users", problem)
        self.assertIn("app.asar (-rw-------)", problem)

    def test_group_read_alone_is_not_enough(self) -> None:
        # The user that runs the app is neither root nor in root's group.
        self.assertEqual(len(self.problems({f"{self.ROOT_OF_APP}resources/app.asar": "-rw-r-----"})), 1)

    def test_every_unreadable_file_is_counted(self) -> None:
        listing = {f"{self.ROOT_OF_APP}resources/file{index}": "-rw-------" for index in range(5)}
        (problem,) = self.problems(listing)
        self.assertIn("5 Electron file(s)", problem)

    def test_a_symbolic_link_and_files_outside_the_app_are_ignored(self) -> None:
        listing = {
            f"{self.ROOT_OF_APP}libGLESv2.so": "l",
            "usr/lib/agent-harbor/pkg/0.6.17/bin/ah": "-rwx------",
            "etc/agent-harbor/config": "-rw-------",
        }
        self.assertEqual(self.problems(listing), [])


if __name__ == "__main__":
    unittest.main()
