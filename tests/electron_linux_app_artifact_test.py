#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Electron Linux x64 app hand-over between release jobs (BPP-M2m).

scripts/electron-linux-app-artifact.py packs the unpacked app the Electron x64
job built, and the Linux packages job unpacks it for the unified
`agent-harbor` packages and checks those packages afterwards
(specs/Packaging.md § "WebUI embedding and verification", Build contract).

These cases run the real module on real files: a real tar archive, a real
unpack, and real `.deb`, `.rpm`, `.apk` and Arch packages built by nfpm (the
tool scripts/build-lightweight-packages.sh uses) with the Electron mapping
read from packaging/nfpm/agent-harbor.yaml, then read back with the same
extractors the release job has (dpkg-deb, bsdtar, zstd).

Mock justification: the app tree is a small synthetic tree (an executable, a
non-executable file, a relative symlink, a nested directory and the
`resources/cli/` directory the manifest lists), not the several-hundred-MB
Electron app. The code under test handles any tree the same way, and the real
app is checked by the release dry run (BPP-M2m Verification). The derivation
map is a fixed fixture: the evaluation that produces it is exercised against
real Nix in tests/electron_linux_release_channels.py
(`unified_packages_reuse_electron_linux_x64_app`).
"""

from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/electron-linux-app-artifact.py"
NFPM_CONFIG = ROOT / "packaging/nfpm/agent-harbor.yaml"
COMMIT = "0123456789abcdef0123456789abcdef01234567"
VERSION = "0.6.17"
DERIVATIONS = {
    "ah-portable-release": "/nix/store/" + "a" * 32 + "-ah-musl-static-x86_64-unknown-linux-musl-0.1.0.drv",
    "ah-background-portable-release": "/nix/store/" + "b" * 32 + "-agent-harbor-background-portable.drv",
}


def load_module():
    spec = importlib.util.spec_from_file_location("electron_linux_app_artifact", SCRIPT)
    assert spec and spec.loader, SCRIPT
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


artifact = load_module()


def make_app(root: Path) -> Path:
    app = root / "linux-unpacked"
    (app / "resources/cli").mkdir(parents=True)
    (app / "resources/app/nested/deeper").mkdir(parents=True)
    executable = app / "agent-harbor-gui"
    executable.write_bytes(b"\x7fELF fixture executable\n")
    executable.chmod(0o755)
    cli = app / "resources/cli/ah"
    cli.write_bytes(b"fixture ah\n")
    cli.chmod(0o755)
    (app / "resources/app/nested/deeper/data.json").write_text('{"fixture": true}\n')
    (app / "resources/app/nested/deeper/data.json").chmod(0o644)
    (app / "LICENSE.electron.txt").write_text("fixture licence\n")
    (app / "LICENSE.electron.txt").chmod(0o644)
    (app / "resources/app/nested/link-to-data").symlink_to("deeper/data.json")
    return app


def nfpm_electron_entry() -> tuple[str, str]:
    """The `${ELECTRON_DIR}` contents entry of the unified package's nfpm config."""
    text = NFPM_CONFIG.read_text()
    match = re.search(r"^  - src: \$\{ELECTRON_DIR\}/\n    dst: (\S+)\n    type: (\S+)\n", text, re.MULTILINE)
    assert match, "packaging/nfpm/agent-harbor.yaml lost its ${ELECTRON_DIR} mapping"
    return match.group(1), match.group(2)


def build_packages(app: Path, output: Path, version: str = VERSION,
                   bindir: Path | None = None) -> dict[str, Path]:
    """Build the four formats with nfpm, mapping `app` the way the unified package does.

    `bindir`, when given, is the payload's bin/: each file in it is installed
    at usr/lib/agent-harbor/pkg/<version>/bin/<name>, as the unified package
    installs the CLI.
    """
    destination, kind = nfpm_electron_entry()
    destination = destination.replace("${VERSION}", version)
    contents = [{"src": f"{app}/", "dst": destination, "type": kind}]
    for binary in sorted(bindir.iterdir()) if bindir else ():
        contents.append({"src": str(binary), "dst": f"/usr/lib/agent-harbor/pkg/{version}/bin/{binary.name}",
                         "file_info": {"mode": 0o755}})
    output.mkdir(parents=True, exist_ok=True)
    config = output / "nfpm.yaml"
    config.write_text(json.dumps({
        "name": "agent-harbor", "arch": "amd64", "platform": "linux", "version": version,
        "maintainer": "BPP-M2m test <bpp-m2m@localhost>", "description": "fixture",
        "contents": contents,
    }))
    packages = {}
    for packager in ("deb", "rpm", "apk", "archlinux"):
        directory = output / packager
        directory.mkdir()
        result = subprocess.run(["nfpm", "package", "--config", str(config), "--packager", packager,
                                 "--target", f"{directory}/"], capture_output=True, text=True)
        if result.returncode:
            raise AssertionError(f"nfpm {packager} failed: {result.stderr}")
        (packages[packager],) = list(directory.iterdir())
    return packages


class ArtifactTest(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp(prefix="electron-linux-app-artifact-"))
        self.addCleanup(shutil.rmtree, self.work, True)
        self.app = make_app(self.work / "source")
        self.out = self.work / "artifact"
        self.manifest = artifact.pack(self.app, DERIVATIONS, self.out, commit=COMMIT, version=VERSION)

    def unpack(self, **overrides):
        options = {"commit": COMMIT, "version": VERSION, "derivations": dict(DERIVATIONS)}
        options.update(overrides)
        return artifact.unpack(self.out, self.work / "release" / VERSION / "linux-unpacked", **options)

    def assert_refused(self, message: str, **overrides) -> None:
        with self.assertRaises(artifact.ArtifactError) as raised:
            self.unpack(**overrides)
        self.assertIn(message, str(raised.exception))
        self.assertFalse((self.work / "release" / VERSION / "linux-unpacked").exists(),
                         "a refused artifact must not be unpacked")

    def test_round_trip_keeps_modes_links_and_content(self) -> None:
        self.assertEqual(sorted(path.name for path in self.out.iterdir()),
                         sorted([artifact.ARCHIVE_NAME, artifact.MANIFEST_NAME]))
        written = json.loads((self.out / artifact.MANIFEST_NAME).read_text())
        self.assertEqual(written, self.manifest)
        self.assertEqual(written["commit"], COMMIT)
        self.assertEqual(written["version"], VERSION)
        self.assertEqual(written["derivations"], DERIVATIONS)
        self.assertEqual(written["cli_sha256"], {"ah": artifact.file_sha256(self.app / "resources/cli/ah")})
        self.assertEqual(written["archive_sha256"], artifact.file_sha256(self.out / artifact.ARCHIVE_NAME))
        source_digests = artifact.digests(artifact.tree_records(self.app))
        self.assertEqual((written["tree_sha256"], written["content_sha256"]), source_digests)

        # The archive is what pack promises: sorted names under linux-unpacked/, numeric owners.
        with tarfile.open(self.out / artifact.ARCHIVE_NAME) as tar:
            members = tar.getmembers()
        names = [member.name for member in members]
        self.assertEqual(names[0], "linux-unpacked")
        self.assertEqual(names[1:], sorted(names[1:]))
        self.assertTrue(all(member.uid == 0 and member.gid == 0 and not member.uname for member in members))

        destination = self.work / "release" / VERSION / "linux-unpacked"
        destination.mkdir(parents=True)
        (destination / "stale-file-from-an-earlier-build").write_text("stale\n")
        self.unpack()
        self.assertEqual(artifact.digests(artifact.tree_records(destination)), source_digests)
        self.assertFalse((destination / "stale-file-from-an-earlier-build").exists())
        self.assertTrue(os.access(destination / "agent-harbor-gui", os.X_OK))
        self.assertFalse(os.access(destination / "LICENSE.electron.txt", os.X_OK))
        link = destination / "resources/app/nested/link-to-data"
        self.assertTrue(link.is_symlink())
        self.assertEqual(os.readlink(link), "deeper/data.json")
        self.assertEqual(sorted(path.name for path in destination.parent.iterdir()), ["linux-unpacked"],
                         "unpack left its staging directory behind")

    def test_tree_digest_sees_a_mode_the_content_digest_ignores(self) -> None:
        before = artifact.digests(artifact.tree_records(self.app))
        (self.app / "LICENSE.electron.txt").chmod(0o755)
        after = artifact.digests(artifact.tree_records(self.app))
        self.assertNotEqual(before[0], after[0])
        self.assertEqual(before[1], after[1])

    def test_refuses_one_changed_byte_in_the_archive(self) -> None:
        archive = self.out / artifact.ARCHIVE_NAME
        data = bytearray(archive.read_bytes())
        offset = data.index(b"fixture ah\n")
        data[offset] ^= 0x01
        archive.write_bytes(bytes(data))
        self.assert_refused("the archive's SHA-256 is")

    def test_refuses_another_commit(self) -> None:
        self.assert_refused(f"built from commit {COMMIT}, this checkout is {'f' * 40}", commit="f" * 40)

    def test_refuses_another_version(self) -> None:
        self.assert_refused(f"the app is version {VERSION}, electron-app/package.json says 0.6.18",
                            version="0.6.18")

    def test_refuses_another_derivation(self) -> None:
        other = dict(DERIVATIONS)
        other["ah-portable-release"] = "/nix/store/" + "c" * 32 + "-ah-musl-static-x86_64-unknown-linux-musl-0.1.0.drv"
        self.assert_refused("the app's CLI derivations differ from this checkout's evaluation: ah-portable-release",
                            derivations=other)

    def test_refuses_a_tree_that_unpacks_differently_from_the_manifest(self) -> None:
        manifest = json.loads((self.out / artifact.MANIFEST_NAME).read_text())
        manifest["tree_sha256"] = "0" * 64
        (self.out / artifact.MANIFEST_NAME).write_text(json.dumps(manifest))
        self.assert_refused("the unpacked tree's digest is")

    def test_refuses_an_archive_entry_outside_the_app(self) -> None:
        archive = self.out / artifact.ARCHIVE_NAME
        with tarfile.open(archive, "w") as tar:
            entry = tarfile.TarInfo("linux-unpacked/../escaped")
            tar.addfile(entry, None)
        manifest = json.loads((self.out / artifact.MANIFEST_NAME).read_text())
        manifest["archive_sha256"] = artifact.file_sha256(archive)
        (self.out / artifact.MANIFEST_NAME).write_text(json.dumps(manifest))
        self.assert_refused("unexpected path in the archive")
        self.assertFalse((self.work / "release" / VERSION / "escaped").exists())

    def test_refuses_a_link_leaving_the_app(self) -> None:
        (self.app / "resources/app/nested/link-to-data").unlink()
        (self.app / "resources/app/nested/link-to-data").symlink_to("../../../../outside")
        artifact.pack(self.app, DERIVATIONS, self.out, commit=COMMIT, version=VERSION)
        self.assert_refused("a link leaves the app")

    def test_refuses_a_chain_of_links_leaving_the_app(self) -> None:
        # Each link looks harmless on its own (`loop -> .` stays at the root,
        # `chained`'s target is lexically inside), but resolved together they
        # point above the app.
        (self.app / "loop").symlink_to(".")
        (self.app / "chained").symlink_to("loop/loop/loop/../../..")
        artifact.pack(self.app, DERIVATIONS, self.out, commit=COMMIT, version=VERSION)
        self.assert_refused("a link leaves the app: 'chained'")

    def test_refuses_an_entry_written_through_a_link_leaving_the_app(self) -> None:
        archive = self.out / artifact.ARCHIVE_NAME
        with tarfile.open(archive, "w") as tar:
            for name, target in (("linux-unpacked/loop", "."), ("linux-unpacked/up", "loop/loop/../..")):
                link = tarfile.TarInfo(name)
                link.type = tarfile.SYMTYPE
                link.linkname = target
                tar.addfile(link)
            entry = tarfile.TarInfo("linux-unpacked/up/escaped")
            tar.addfile(entry, None)
        manifest = json.loads((self.out / artifact.MANIFEST_NAME).read_text())
        manifest["archive_sha256"] = artifact.file_sha256(archive)
        (self.out / artifact.MANIFEST_NAME).write_text(json.dumps(manifest))
        self.assert_refused("cannot unpack")
        # The link resolves to release/<version>/, beside the staging directory.
        self.assertEqual(sorted(path.name for path in (self.work / "release" / VERSION).iterdir()), [])

    def test_derivation_lines_are_parsed_strictly(self) -> None:
        text = "".join(f"{name}\t{path}\n" for name, path in DERIVATIONS.items())
        self.assertEqual(artifact.parse_derivations(text), DERIVATIONS)
        for bad, message in ((text + "oops\n", "not an <attribute>"),
                             (text + text, "attribute listed twice"),
                             (f"ah-portable-release\t{DERIVATIONS['ah-portable-release']}\n", "lack the CLI or the Background")):
            with self.subTest(message=message), self.assertRaises(artifact.ArtifactError) as raised:
                artifact.parse_derivations(bad)
            self.assertIn(message, str(raised.exception))


class CliExtractTest(unittest.TestCase):
    """`unpack --cli-dir`: the app's CLI, checked, for build-linux's payloads.

    v0.6.18's release built ah-portable-release once per job and the bytes
    differed, so the unified packages carried another `ah` than the app's
    (issues/2026-12-07-ah-portable-release-is-not-byte-reproducible.org).
    """

    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp(prefix="electron-linux-app-cli-"))
        self.addCleanup(shutil.rmtree, self.work, True)
        source = make_app(self.work / "source")
        second = source / "resources/cli/oq"
        second.write_bytes(b"fixture oq\n")
        second.chmod(0o755)
        self.manifest = artifact.pack(source, DERIVATIONS, self.work / "artifact", commit=COMMIT, version=VERSION)
        self.app = self.work / "release" / VERSION / "linux-unpacked"
        artifact.unpack(self.work / "artifact", self.app, commit=COMMIT, version=VERSION,
                        derivations=dict(DERIVATIONS))
        self.cli_dir = self.work / "cli"

    def assert_refused(self, message: str, manifest: dict | None = None) -> None:
        with self.assertRaises(artifact.ArtifactError) as raised:
            artifact.extract_cli(self.app, manifest or self.manifest, self.cli_dir)
        self.assertIn(message, str(raised.exception))
        self.assertFalse(self.cli_dir.exists(), "a refusal left the CLI directory behind")
        self.assertEqual([path.name for path in self.work.iterdir() if path.name.startswith(".cli-")], [])

    def test_copies_each_recorded_file_with_its_bytes_and_mode(self) -> None:
        extracted = artifact.extract_cli(self.app, self.manifest, self.cli_dir)
        self.assertEqual(extracted, self.manifest["cli_sha256"])
        self.assertEqual(sorted(path.name for path in self.cli_dir.iterdir()), ["ah", "oq"])
        for name in ("ah", "oq"):
            copy = self.cli_dir / name
            self.assertEqual(copy.read_bytes(), (self.app / "resources/cli" / name).read_bytes())
            self.assertTrue(os.access(copy, os.X_OK), name)

    def test_refuses_a_file_whose_bytes_differ_from_the_manifest(self) -> None:
        (self.app / "resources/cli/ah").write_bytes(b"another ah\n")
        self.assert_refused("resources/cli/ah has SHA-256")

    def test_refuses_a_file_the_manifest_does_not_name(self) -> None:
        (self.app / "resources/cli/extra").write_bytes(b"extra\n")
        self.assert_refused("the manifest names ['ah', 'oq']")

    def test_refuses_a_missing_file_the_manifest_names(self) -> None:
        (self.app / "resources/cli/oq").unlink()
        self.assert_refused("holds ['ah']")

    def test_refuses_a_manifest_without_cli_digests(self) -> None:
        self.assert_refused("records no CLI files", {**self.manifest, "cli_sha256": {}})

    def test_refuses_an_existing_cli_directory(self) -> None:
        self.cli_dir.mkdir()
        with self.assertRaises(artifact.ArtifactError) as raised:
            artifact.extract_cli(self.app, self.manifest, self.cli_dir)
        self.assertIn("the CLI directory exists", str(raised.exception))
        self.assertEqual(list(self.cli_dir.iterdir()), [])


class PackageTest(unittest.TestCase):
    """verify-package against real nfpm packages."""

    @classmethod
    def setUpClass(cls) -> None:
        for tool in ("nfpm", "dpkg-deb", "bsdtar", "zstd"):
            if not shutil.which(tool):
                raise AssertionError(f"{tool} is not on PATH: run inside the dev shell")
        cls.work = Path(tempfile.mkdtemp(prefix="electron-linux-app-packages-"))
        cls.app = make_app(cls.work / "source")
        cls.manifest = artifact.pack(cls.app, DERIVATIONS, cls.work / "artifact", commit=COMMIT, version=VERSION)
        # The release version and the package version differ in dry runs (git describe).
        cls.packages = build_packages(cls.app, cls.work / "good", version="0.6.17-12-gabcdef0")
        changed = make_app(cls.work / "changed")
        (changed / "resources/app/nested/deeper/data.json").write_text('{"fixture": false}\n')
        cls.changed_packages = build_packages(changed, cls.work / "bad")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_accepts_each_format_built_from_the_app(self) -> None:
        for packager, package in self.packages.items():
            with self.subTest(packager=packager):
                version, records = artifact.package_records(package)
                self.assertEqual(version, "0.6.17-12-gabcdef0")
                # Vacuity guard: the package really carries the tree, link included.
                self.assertEqual(records["resources/app/nested/link-to-data"], ("l", 0, "deeper/data.json"))
                self.assertEqual(len(records), 5, sorted(records))
                self.assertEqual(artifact.verify_package(self.manifest, package), self.manifest["content_sha256"])

    def test_refuses_each_format_built_from_a_tree_with_one_changed_file(self) -> None:
        for packager, package in self.changed_packages.items():
            with self.subTest(packager=packager), self.assertRaises(artifact.ArtifactError) as raised:
                artifact.verify_package(self.manifest, package)
            self.assertIn("its Electron tree's content digest is", str(raised.exception))

    def test_refuses_a_package_without_the_electron_tree(self) -> None:
        empty = self.work / "empty-app"
        (empty / "resources/cli").mkdir(parents=True, exist_ok=True)
        output = self.work / "empty"
        output.mkdir(exist_ok=True)
        package = build_packages(empty, output)["deb"]
        with self.assertRaises(artifact.ArtifactError) as raised:
            artifact.verify_package(self.manifest, package)
        self.assertIn("its Electron tree has no files", str(raised.exception))

    def test_cli_verify_unified_selects_the_unified_package_of_each_format(self) -> None:
        dist = self.work / "dist"
        dist.mkdir(exist_ok=True)
        for package in self.packages.values():
            shutil.copy2(package, dist / package.name)
        # Decoys the unified selection must not take: split packages and a
        # Nix-bundler package, each built from the changed tree.
        for package in self.changed_packages.values():
            decoy = package.name.replace("agent-harbor", "agent-harbor-fs", 1)
            shutil.copy2(package, dist / decoy)
        shutil.copy2(self.changed_packages["deb"], dist / "agent-harbor-nix_1.0_amd64.deb")
        self.assertEqual(sorted(path.name for path in artifact.unified_packages(dist)),
                         sorted(package.name for package in self.packages.values()))
        manifest = self.work / "artifact" / artifact.MANIFEST_NAME
        result = subprocess.run([sys.executable, str(SCRIPT), "verify-unified", "--manifest", str(manifest),
                                 "--dist", str(dist)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count("Electron tree matches electron-linux-x64-app"), 4, result.stdout)
        # One unified package swapped for the changed build fails the command.
        deb = next(dist.glob("agent-harbor_*_amd64.deb"))
        shutil.copy2(self.changed_packages["deb"], deb)
        result = subprocess.run([sys.executable, str(SCRIPT), "verify-unified", "--manifest", str(manifest),
                                 "--dist", str(dist)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("its Electron tree's content digest is", result.stderr)
        # A missing format is refused, not skipped.
        deb.unlink()
        with self.assertRaises(artifact.ArtifactError) as raised:
            artifact.unified_packages(dist)
        self.assertIn("expected one unified agent-harbor deb package", str(raised.exception))


class LinkedCliPackageTest(unittest.TestCase):
    """verify-package follows the app's CLI links into the package's bin/ (BPP-M2p size follow-up).

    The nFPM package carries the app with resources/cli/<name> as a relative
    link to the payload's bin/<name> (scripts/stage-nfpm-electron-tree.sh),
    while the manifest records the app electron-builder built, whose
    resources/cli/ holds the files. The content digest keeps its meaning: a
    link that leaves the app is replaced by the package file it resolves to,
    so the package passes exactly when that file has the bytes the manifest
    recorded. Real nfpm packages, the real staging script; the app is
    make_app()'s small tree (see the module's mock justification).
    """

    LINK = "resources/cli/ah"

    @classmethod
    def setUpClass(cls) -> None:
        for tool in ("nfpm", "dpkg-deb", "bsdtar", "zstd"):
            if not shutil.which(tool):
                raise AssertionError(f"{tool} is not on PATH: run inside the dev shell")
        cls.work = Path(tempfile.mkdtemp(prefix="electron-linux-app-linked-"))
        cls.app = make_app(cls.work / "source")
        cls.manifest = artifact.pack(cls.app, DERIVATIONS, cls.work / "artifact", commit=COMMIT, version=VERSION)
        cls.staged = cls.work / "staged"
        result = subprocess.run(["bash", str(ROOT / "scripts/stage-nfpm-electron-tree.sh"), str(cls.app),
                                 str(cls.staged), "ah", "oq"], capture_output=True, text=True)
        assert result.returncode == 0, result.stderr
        cls.packages = {}
        for label, ah in (("same", b"fixture ah\n"), ("other", b"another ah\n")):
            bindir = cls.work / f"bin-{label}"
            bindir.mkdir()
            (bindir / "ah").write_bytes(ah)
            cls.packages[label] = build_packages(cls.staged, cls.work / label, bindir=bindir)
        # A link that leaves the app for a path the package does not carry.
        dangling = cls.work / "dangling-app"
        shutil.copytree(cls.staged, dangling, symlinks=True)
        (dangling / cls.LINK).unlink()
        (dangling / cls.LINK).symlink_to("../../../../../bin/missing-ah")
        cls.packages["dangling"] = build_packages(dangling, cls.work / "dangling", bindir=cls.work / "bin-same")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def test_the_staged_tree_links_the_cli(self) -> None:
        # Vacuity guard: the staged app's ah is a link, the source's a file.
        self.assertEqual(os.readlink(self.staged / self.LINK), "../../../../../bin/ah")
        self.assertTrue((self.app / self.LINK).is_file() and not (self.app / self.LINK).is_symlink())
        self.assertNotEqual(artifact.digests(artifact.tree_records(self.staged))[1], self.manifest["content_sha256"])

    def test_a_link_to_the_same_bytes_passes_in_every_format(self) -> None:
        for packager, package in self.packages["same"].items():
            with self.subTest(packager=packager):
                _, records = artifact.package_records(package)
                self.assertEqual(records[self.LINK], ("f", 0, self.manifest["cli_sha256"]["ah"]))
                self.assertEqual(artifact.verify_package(self.manifest, package), self.manifest["content_sha256"])

    def test_a_link_to_other_bytes_is_refused(self) -> None:
        for packager, package in self.packages["other"].items():
            with self.subTest(packager=packager), self.assertRaises(artifact.ArtifactError) as raised:
                artifact.verify_package(self.manifest, package)
            self.assertIn("its Electron tree's content digest is", str(raised.exception))

    def test_a_link_to_a_path_the_package_lacks_is_refused(self) -> None:
        for packager, package in self.packages["dangling"].items():
            with self.subTest(packager=packager), self.assertRaises(artifact.ArtifactError) as raised:
                artifact.package_records(package)
            self.assertIn("resources/cli/ah links to ../../../../../bin/missing-ah, which is not a file "
                          "the package carries", str(raised.exception))


class CommandLineTest(unittest.TestCase):
    """pack and unpack through the CLI, reading the commit and version of a real Git checkout."""

    def test_pack_reads_head_and_package_json(self) -> None:
        work = Path(tempfile.mkdtemp(prefix="electron-linux-app-cli-"))
        self.addCleanup(shutil.rmtree, work, True)
        root = work / "checkout"
        (root / "electron-app").mkdir(parents=True)
        (root / "electron-app/package.json").write_text(json.dumps({"version": VERSION}))
        environment = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        environment.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull)
        git = ["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@localhost",
               "-c", "commit.gpgsign=false", "-c", f"core.hooksPath={work / 'no-hooks'}"]
        subprocess.run(git[:3] + ["init", "--quiet"], check=True, env=environment)
        subprocess.run(git + ["add", "electron-app/package.json"], check=True, env=environment)
        subprocess.run(git + ["commit", "--quiet", "-m", "fixture"], check=True, env=environment)
        head = subprocess.run(git[:3] + ["rev-parse", "HEAD"], check=True, env=environment,
                              capture_output=True, text=True).stdout.strip()
        make_app(root / "electron-app/release" / VERSION)
        derivations = work / "derivations.tsv"
        derivations.write_text("".join(f"{name}\t{path}\n" for name, path in DERIVATIONS.items()))
        output = work / "out"
        result = subprocess.run([sys.executable, str(SCRIPT), "--root", str(root), "pack", "--derivations",
                                 str(derivations), "--output-dir", str(output)],
                                capture_output=True, text=True, env=environment)
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = json.loads((output / artifact.MANIFEST_NAME).read_text())
        self.assertEqual((manifest["commit"], manifest["version"]), (head, VERSION))
        self.assertEqual(manifest["derivations"], DERIVATIONS)
        # The unpack half with the checkout's own facts (the derivation
        # evaluation is the release-channels case's job).
        destination = work / "unpacked"
        artifact.unpack(output, destination, commit=head, version=VERSION, derivations=DERIVATIONS)
        self.assertEqual(artifact.digests(artifact.tree_records(destination))[0], manifest["tree_sha256"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
