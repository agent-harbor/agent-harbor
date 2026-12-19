#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""No published artifact names a machine of Agent Harbor's internal fleet.

issues/2026-12-13-the-dev-channel-ah-embeds-internal-fleet-host-names-and-milestone-measurement-notes.org:
a dev-channel `ah` built from `agents` carried fleet host names and milestone
measurement notes in string literals, in the embedded ah-lib tree and in the
embedded web UI bundle, and the Electron app's main code carried more.
scripts/check-release-fleet-names.py refuses such an artifact;
scripts/release-fleet-names.txt is the one list of names.

Checked here:

1. The checker refuses a listed name in any spelling the list promises
   (case, `_`, space or no separator), and not inside a longer word. It
   finds a name inside nested containers (a tarball holding a .deb holding
   an xz tarball, a zip, gzip streams) and says where. It counts the
   positive control per artifact, so one artifact cannot vouch for an
   unreadable neighbour; it needs no control for text or images; it fails
   on a container it cannot open.
2. A real compiled, optimised and stripped binary with a planted name is
   refused, and the same program without it passes (needs `cc`).
3. What ships verbatim from source is clean: the ah-lib tree `ah` embeds,
   the Electron app's main-process code (bundled without minification, so
   its comments ship too) and the public docs site.
4. The workflows: each Linux tarball job scans every `ah` it ships before
   uploading; one release job scans every artifact any job publishes or
   stages, and every such job requires its success; the install script is
   scanned before its own deploy; CI scans the `ah` every change builds; the
   CodeTracer test kit and the public docs sync scan what they publish
   before publishing it. No scan step can be skipped or have its failure
   ignored.
5. Optionally, with AH_FLEET_NAMES_BINARY=/path/to/ah, a built `ah` is clean.

No mocks: every check runs the real script on real bytes, real archives and
a real compiler's output.
"""

from __future__ import annotations

import gzip
import io
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHECK = ROOT / "scripts" / "check-release-fleet-names.py"
NAMES = ROOT / "scripts" / "release-fleet-names.txt"
WORKFLOWS = ROOT / ".github" / "workflows"
RELEASE = WORKFLOWS / "release.yml"
TARBALL_SCRIPT = ROOT / "scripts" / "package-portable-linux-tarballs.sh"
#: The scan command and its arguments, which a folded `run: >-` may spread
#: over several lines; they end at a blank line or a comment.
CHECK_STEP = re.compile(r"\bjust check-release-fleet-names\s+(?P<args>(?:(?!\n\s*\n|\n\s*#).)+)", re.S)
GATE_JOB = "release-fleet-names-gate"
#: A step or job that publishes or stages something outside the run.
PUBLISHES = re.compile(r"gh release (?:create|upload)|\brclone\b|upload-[a-z-]+-cloudflare\.sh|wrangler pages deploy"
                       r"|\bgit push\b")


def run_check(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([sys.executable, "-I", str(CHECK), *args], capture_output=True, text=True, timeout=600)


def tar_gz(members: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def tar_xz(members: dict[str, bytes]) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:xz") as archive:
        for name, data in members.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def ar(members: dict[str, bytes]) -> bytes:
    """A Unix ar archive, the container of a .deb (deb(5))."""
    out = bytearray(b"!<arch>\n")
    for name, data in members.items():
        out += f"{name + '/':<16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}`\n".encode()
        out += data + (b"\n" if len(data) % 2 else b"")
    return bytes(out)


# --- workflow parsing -----------------------------------------------------------

def jobs(workflow: Path) -> dict[str, str]:
    """A workflow's jobs, name to body text."""
    parts = re.split(r"^  ([a-z0-9-]+):\n", workflow.read_text().partition("\njobs:\n")[2], flags=re.M)[1:]
    return dict(zip(parts[::2], parts[1::2]))


def steps_of(body: str) -> list[str]:
    return re.split(r"^      - ", body.partition("\n    steps:\n")[2], flags=re.M)[1:]


def needs_of(body: str) -> set[str]:
    match = re.search(r"^    needs:\s*(\[[^\]]*\]|[a-z0-9-]+)", body, re.M)
    return set(re.findall(r"[a-z0-9-]+", match.group(1))) if match else set()


def condition_of(body: str) -> str:
    match = re.search(r"^    if:(.*?)(?=^    [a-z-]+:)", body, re.M | re.S)
    return match.group(1) if match else ""


def check_steps(steps: list[str]) -> list[tuple[int, list[str], str]]:
    found = []
    for index, step in enumerate(steps):
        for match in CHECK_STEP.finditer(step):
            found.append((index, match.group("args").split(), step))
    return found


def assert_unconditional(test: unittest.TestCase, step: str, where: str) -> None:
    test.assertNotRegex(step, r"(?m)^        if:", f"{where}: the fleet-name scan step is conditional")
    test.assertNotIn("continue-on-error", step, f"{where}: the fleet-name scan's failure is ignored")


def code_of(step: str) -> str:
    """A step without its comment lines, which may mention what they do not run."""
    return "\n".join(line for line in step.splitlines() if not line.lstrip().startswith("#"))


def first(steps: list[str], pattern: str) -> int | None:
    return next((i for i, step in enumerate(steps) if re.search(pattern, step)), None)


class CheckerTest(unittest.TestCase):
    """Point 1: the checker on real bytes and real archives."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="fleet-names-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def write(self, name: str, data: bytes) -> Path:
        path = self.tmp / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def test_a_listed_name_in_a_binary_is_refused_and_located(self) -> None:
        binary = self.write("ah", b"\x7fELF\x00agent-harbor\x00read on NixOS-CI-Bare-003\x00\xff")
        result = run_check(str(binary))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("NixOS-CI-Bare-003", result.stderr)
        self.assertIn(f"{binary} @ ", result.stderr)

    def test_every_listed_name_in_every_promised_spelling_is_refused(self) -> None:
        samples = ["nixos-ci-bare-004", "gpu-server-002", "xps-nixos", "home-pc", "macbook-2012", "eli-pc", "m1-mini",
                   "gpu_server_002", "GPU Server 002", "nixos_ci_bare_3", "M1 Mini", "Home_PC",
                   "gpuserver002", "homepc", "xpsnixos", "m1mini", "highmemserver", "high-mem-server",
                   "eli-gpu-laptop", "macbook-2009", "win-ci-bare-001", "eli_pc"]
        for sample in samples:
            with self.subTest(sample=sample):
                result = run_check(str(self.write("sample.txt", f"measured on {sample}, 2026".encode())))
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                # Refused for the name, not for some other reason.
                self.assertIn(f": {sample}  …", result.stderr)

    def test_a_name_inside_a_longer_word_is_not_refused(self) -> None:
        # Nor `eli-pc` joined: `elipC` is Vietnamese text in Chromium's
        # locale data, which every Electron package carries.
        for sample in ("chrome-pcm", "deli-pc", "gpu-server-002x", "elipCông", "elipc"):
            with self.subTest(sample=sample):
                result = run_check(str(self.write("sample.txt", sample.encode())))
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_name_under_a_directory_is_refused(self) -> None:
        self.write("bundle/index.js", b'const x="agent-harbor";')
        self.write("bundle/assets/call.js", b'label:"MiniCPM-o speech-to-speech (gpu-server-002)"')
        result = run_check(str(self.tmp / "bundle"))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("call.js", result.stderr)

    def test_a_name_in_nested_packages_is_refused_and_located(self) -> None:
        # A tarball holding a .deb whose data.tar.xz holds the binary: the
        # shape of a release's nFPM packages.
        binary = b"\x7fELF\x00agent-harbor\x00(xps-nixos, 2026-12-08)\x00"
        deb = ar({"debian-binary": b"2.0\n", "control.tar.gz": tar_gz({"control": b"Package: x\n"}),
                  "data.tar.xz": tar_xz({"usr/bin/ah": binary})})
        artifact = self.write("dist/packages.tar.gz", tar_gz({"agent-harbor_1_amd64.deb": deb}))
        result = run_check(str(artifact))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("xps-nixos", result.stderr)
        self.assertRegex(result.stderr, r"agent-harbor_1_amd64\.deb!.*usr/bin/ah")

    def test_a_name_in_a_zip_is_refused(self) -> None:
        buffer = io.BytesIO()
        with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("app/main.js", "agent-harbor; source: '(m1-mini, headless)'")
        result = run_check(str(self.write("app.zip", buffer.getvalue())))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("m1-mini", result.stderr)

    def test_clean_archives_pass(self) -> None:
        deb = ar({"debian-binary": b"2.0\n", "data.tar.xz": tar_xz({"usr/bin/ah": b"\x00agent-harbor\x00host:laptop"})})
        result = run_check(str(self.write("ok.deb", deb)))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("container(s) opened", result.stdout)

    def test_clean_bytes_with_the_control_pass(self) -> None:
        result = run_check(str(self.write("ah", b"\x00Agent-Harbor\x00hub.home.arpa\x00host:laptop\x00")))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("control seen 1 time(s)", result.stdout)

    def test_an_unreadable_binary_without_the_control_fails_even_without_names(self) -> None:
        # Compressed or encrypted bytes: a name in them would not be seen.
        result = run_check(str(self.write("ah", b"\x7fELF\x00" + os.urandom(16384))))
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("no control string 'agent-harbor'", result.stderr)

    def test_a_readable_third_party_binary_needs_no_control(self) -> None:
        # electron-builder's elevate.exe ships beside the installer and names
        # no Agent Harbor string; its own strings are in the clear.
        helper = b"MZ\x90\x00\x03\x00" + b"This program cannot be run in DOS mode.\x00ShellExecuteExW\x00" * 400
        result = run_check(str(self.write("elevate.exe", helper)))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_the_control_is_counted_per_artifact(self) -> None:
        # One readable binary must not vouch for an unreadable neighbour.
        self.write("dist/ah", b"\x7fELF\x00agent-harbor\x00")
        self.write("dist/ah-helper", b"\x7fELF\x00" + os.urandom(16384))
        result = run_check(str(self.tmp / "dist"))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("ah-helper", result.stderr)
        self.assertIn("ok: ", result.stdout)

    def test_package_metadata_does_not_vouch_for_a_compressed_binary(self) -> None:
        # The control is required of each unreadable file itself: a .deb's
        # control file always names Agent Harbor, and must not let a
        # compressed or encrypted binary beside it pass unread.
        deb = ar({"debian-binary": b"2.0\n", "control.tar.gz": tar_gz({"control": b"Package: agent-harbor\n"}),
                  "data.tar.xz": tar_xz({"usr/bin/ah": b"\x7fELF\x00agent-harbor\x00",
                                         "usr/lib/agent-harbor/blob.bin": b"\x00" + os.urandom(16384)})})
        result = run_check(str(self.write("agent-harbor_1_amd64.deb", deb)))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertRegex(result.stderr, r"unreadable: .*usr/lib/agent-harbor/blob\.bin")

    def test_only_the_reviewed_third_party_files_are_allowed_unread(self) -> None:
        # Chromium's resource bundles look compressed (measured on 0.6.17's
        # MSI, NSIS installer, DMG and Electron .deb) and are not built from
        # Agent Harbor's sources; the same bytes under any other name fail.
        blob = b"\x05\x00\x00\x00" + os.urandom(16384)
        self.write("app/resources.pak", blob)
        self.write("app/chrome_100_percent.pak", blob)
        self.write("app/!MsiFileHash", blob)
        self.assertEqual(run_check(str(self.tmp / "app")).returncode, 0)
        self.write("other/resources.pak.bak", blob)
        self.write("other/app.asar", blob)
        result = run_check(str(self.tmp / "other"))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("resources.pak.bak", result.stderr)
        self.assertIn("app.asar", result.stderr)

    def test_an_unreadable_file_holding_the_control_passes(self) -> None:
        packed = b"\x00" + os.urandom(16384) + b"agent-harbor" + os.urandom(16384)
        result = run_check(str(self.write("ah.packed", packed)))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_compressed_binary_is_opened_not_waved_through(self) -> None:
        artifact = self.write("ah.gz", gzip.compress(b"\x7fELF\x00agent-harbor\x00gpu-server-002\x00"))
        result = run_check(str(artifact))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("gpu-server-002", result.stderr)

    def test_text_and_images_need_no_control(self) -> None:
        self.write("dist/latest.yml", b"version: 1.0.0\n")
        self.write("dist/app.blockmap", gzip.compress(b'{"version":"2","files":[]}'))
        self.write("dist/icon.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR")
        result = run_check(str(self.tmp / "dist"))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_container_that_cannot_be_opened_fails(self) -> None:
        result = run_check(str(self.write("broken.tar.gz", gzip.compress(b"agent-harbor" * 100)[:40])))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("cannot open", result.stderr)

    @unittest.skipUnless(shutil.which("7zz") or shutil.which("7z"), "7zz opens 7z, DMG, MSI and NSIS containers")
    def test_a_name_in_a_7z_archive_is_refused(self) -> None:
        payload = self.write("in/app.asar", b"\x00agent-harbor\x00gpu-server-002")
        archive = self.tmp / "app-64.7z"
        subprocess.run([shutil.which("7zz") or shutil.which("7z"), "a", "-bd", str(archive), str(payload)],
                       check=True, capture_output=True)
        result = run_check(str(archive))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("app-64.7z!", result.stderr)

    def test_an_empty_name_list_is_refused(self) -> None:
        names = self.write("names.txt", b"# only comments\n\n")
        result = run_check("--names", str(names), str(self.write("ah", b"agent-harbor")))
        self.assertEqual(result.returncode, 2, result.stderr)

    def test_a_missing_path_is_refused(self) -> None:
        self.assertEqual(run_check(str(self.tmp / "absent")).returncode, 2)


@unittest.skipUnless(shutil.which("cc"), "needs a C compiler")
class RealBinaryTest(unittest.TestCase):
    """Point 2: a real compiler's optimised, stripped output, not synthetic bytes."""

    PROGRAM = r'''
#include <stdio.h>
static const char about[] = "agent-harbor %s\n";
static const char note[] = "%s";
int main(int argc, char **argv) { printf(about, argc > 1 ? argv[1] : ""); printf(note, NOTE); return 0; }
'''

    def compile(self, note: str) -> Path:
        tmp = Path(tempfile.mkdtemp(prefix="fleet-names-cc-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        source = tmp / "main.c"
        source.write_text(self.PROGRAM)
        binary = tmp / "ah"
        subprocess.run(["cc", "-O2", "-s", f'-DNOTE="{note}"', "-o", str(binary), str(source)], check=True,
                       capture_output=True)
        return binary

    def test_a_planted_name_in_a_compiled_binary_is_refused(self) -> None:
        result = run_check(str(self.compile("measured on gpu-server-002 (Linux x86_64)")))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("gpu-server-002", result.stderr)

    def test_the_same_binary_without_it_passes(self) -> None:
        result = run_check(str(self.compile("measured on Linux x86_64")))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class RpmBuildHostTest(unittest.TestCase):
    """An RPM's header records the host that built it (found in the published 0.6.17)."""

    def test_every_nfpm_package_pins_its_rpm_build_host(self) -> None:
        configs = sorted((ROOT / "packaging" / "nfpm").glob("*.yaml"))
        self.assertTrue(configs)
        for config in configs:
            with self.subTest(config=config.name):
                block = re.search(r"^rpm:\n((?:[ #].*\n|\n)*)", config.read_text(), re.M)
                self.assertIsNotNone(block, "no rpm: block")
                host = re.search(r"^  buildhost: (\S+)$", block.group(1), re.M)
                self.assertIsNotNone(host, "the RPM header would record the build machine's name")
                scan = run_check(str(self.write_text(host.group(1))))
                self.assertEqual(scan.returncode, 0, scan.stderr)

    def write_text(self, text: str) -> Path:
        tmp = Path(tempfile.mkdtemp(prefix="fleet-names-host-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        path = tmp / "buildhost.txt"
        path.write_text(text)
        return path

    @unittest.skipUnless(shutil.which("nfpm") and shutil.which("bsdtar"), "needs nfpm and bsdtar")
    def test_the_build_host_of_a_real_rpm_is_scanned(self) -> None:
        tmp = Path(tempfile.mkdtemp(prefix="fleet-names-rpm-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        (tmp / "payload").write_text("agent-harbor\n")
        for host, refused in (("gpu-server-002", True), ("agent-harbor", False)):
            with self.subTest(host=host):
                (tmp / "nfpm.yaml").write_text(
                    "name: probe\nversion: 1.0.0\narch: amd64\n"
                    "contents:\n  - src: ./payload\n    dst: /usr/share/probe/payload\n"
                    f"rpm:\n  buildhost: {host}\n")
                rpm = tmp / f"probe-{host}.rpm"
                subprocess.run(["nfpm", "package", "-f", "nfpm.yaml", "-p", "rpm", "-t", str(rpm)], cwd=tmp,
                               check=True, capture_output=True)
                scan = run_check(str(rpm))
                self.assertEqual(scan.returncode, 1 if refused else 0, scan.stdout + scan.stderr)


class ShippedTreeTest(unittest.TestCase):
    """Point 3: what ships verbatim from the source tree."""

    def assert_clean(self, *paths: Path) -> None:
        result = run_check(*map(str, paths))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_the_embedded_ah_lib_tree_names_no_fleet_host(self) -> None:
        self.assert_clean(ROOT / "ah-lib")

    def test_the_electron_main_process_code_names_no_fleet_host(self) -> None:
        main = ROOT / "electron-app" / "src" / "main"
        shipped = [p for p in main.rglob("*") if p.is_file() and not re.search(r"\.(test|spec)\.|/__tests__/", str(p))]
        self.assertGreater(len(shipped), 10)
        self.assert_clean(*shipped)

    def test_the_public_docs_site_names_no_fleet_host(self) -> None:
        site = ROOT / "apps" / "docs.agent-harbor.com"
        sources = [p for p in site.rglob("*") if p.is_file() and not {"node_modules", ".next", "out"} & set(p.parts)]
        self.assertGreater(len(sources), 10)
        self.assert_clean(*sources, ROOT / "README.md", ROOT / "llms.txt", ROOT / "llms-full.txt")

    @unittest.skipUnless(os.environ.get("AH_FLEET_NAMES_BINARY"), "set AH_FLEET_NAMES_BINARY to a built ah")
    def test_a_built_ah_names_no_fleet_host(self) -> None:
        """Point 5: the whole binary, as the release scans it."""
        self.assert_clean(Path(os.environ["AH_FLEET_NAMES_BINARY"]))


class ReleaseWorkflowTest(unittest.TestCase):
    """Point 4: nothing is published unscanned."""

    def setUp(self) -> None:
        self.jobs = jobs(RELEASE)

    def tarball_jobs(self) -> set[str]:
        return {name for name, body in self.jobs.items() if "just package-portable-linux-tarballs" in body}

    def test_each_tarball_job_checks_every_ah_it_ships_before_upload(self) -> None:
        shipped = set(re.findall(r"^\s*cp -L (result-[a-z0-9-]+/bin/ah) ", TARBALL_SCRIPT.read_text(), re.M))
        self.assertEqual(self.tarball_jobs(), {"build-linux", "build-portable-linux-aarch64"})
        for job in sorted(self.tarball_jobs()):
            with self.subTest(job=job):
                steps = steps_of(self.jobs[job])
                checks = check_steps(steps)
                self.assertEqual(len(checks), 1, f"{job}: no single fleet-name scan step")
                (index, scanned, step), = checks
                assert_unconditional(self, step, job)
                required = {"result-ah-portable/bin/ah"}
                if first(steps, r"\bjust build-musl-ah\b") is not None:
                    required.add("result-ah-musl/bin/ah")
                self.assertLessEqual(required, shipped)
                self.assertLessEqual(required, set(scanned), f"{job}: an ah ships unchecked")
                musl = first(steps, r"\bjust build-musl-ah\b")
                self.assertTrue(musl is None or musl < index, f"{job}: the scan runs before the musl ah is built")
                upload = first(steps, r"actions/upload-artifact")
                self.assertTrue(upload is not None and index < upload, f"{job}: the scan runs after an upload")
                built = first(steps, r"Build portable ah CLI binary")
                self.assertTrue(built is not None and built < index, f"{job}: the scan runs before ah is built")

    def gate_scanned(self) -> set[str]:
        (index, args, step), = check_steps(steps_of(self.jobs[GATE_JOB]))
        assert_unconditional(self, step, GATE_JOB)
        loop = re.search(r"for name in ([a-z0-9_ -]+); do", step)
        self.assertIsNotNone(loop, "the gate's artifact list moved")
        self.assertIn('"${scan[@]}"', args)
        return set(loop.group(1).split())

    def test_the_gate_scans_every_artifact_any_job_publishes(self) -> None:
        scanned = self.gate_scanned()
        downloaded = set()
        for name, body in self.jobs.items():
            if name in (GATE_JOB, "build-linux", "verify-electron-linux", "verify-linux-packages", "dry-run-summary"):
                continue  # these read artifacts to build or verify, and publish nothing
            downloaded |= set(re.findall(r"download-artifact@\S+\n\s+with:\n\s+name: ([a-z0-9_-]+)", body))
        self.assertTrue(downloaded, "found no published artifacts")
        self.assertLessEqual(downloaded, scanned, "an artifact is published unscanned")
        uploaded = {name for body in self.jobs.values()
                    for name in re.findall(r"upload-artifact@\S+\n\s+with:\n\s+name: ([a-z0-9_-]+)", body)}
        self.assertLessEqual(scanned, uploaded, "the gate lists an artifact no job uploads")
        uploaders = {job for job, body in self.jobs.items()
                     if set(re.findall(r"upload-artifact@\S+\n\s+with:\n\s+name: ([a-z0-9_-]+)", body)) & scanned}
        self.assertLessEqual(uploaders, needs_of(self.jobs[GATE_JOB]), "the gate runs before an artifact it scans exists")
        self.assertNotIn("continue-on-error", self.jobs[GATE_JOB])

    def test_publish_release_scans_everything_it_publishes_first(self) -> None:
        # publish-release.yml promotes earlier runs' artifacts, which may not
        # have passed release.yml's gate: it scans dist/, which every one of
        # its publishing steps reads, before the first of them.
        (name, body), = jobs(WORKFLOWS / "publish-release.yml").items()
        steps = steps_of(body)
        (index, scanned, step), = check_steps(steps)
        assert_unconditional(self, step, "publish-release.yml")
        self.assertEqual(scanned, ["dist"])
        downloaded = first(steps, r"gh run download")
        publishing = [i for i, s in enumerate(steps)
                      if PUBLISHES.search(code_of(s)) or "stage-homebrew-tap" in code_of(s)]
        self.assertTrue(downloaded is not None and downloaded < index, "the scan runs before the download")
        self.assertTrue(publishing and index < min(publishing), "something is published before the scan")
        for i in publishing:
            sources = re.findall(r"(?:dist/\*|--(?:artifact|tarball|dmg)-dir ([^\s;]+))", steps[i])
            self.assertTrue(sources, f"publishing step {i} names no source")
            self.assertTrue(all(source in ("", "dist") for source in sources), f"step {i} publishes from {sources}")

    def test_every_job_that_publishes_requires_the_gate(self) -> None:
        publishers = {name for name, body in self.jobs.items() if PUBLISHES.search(body) or "homebrew-tap" in name}
        self.assertLessEqual({"publish", "build-and-upload-repos", "stage-homebrew-tap-release-assets",
                              "stage-windows-dry-run", "deploy-install-script"}, publishers)
        for name in sorted(publishers):
            body = self.jobs[name]
            with self.subTest(job=name):
                if name == "republish-windows":
                    # Re-uploads files a gated release already published.
                    self.assertIn("inputs.republish_tag != ''", condition_of(body))
                    continue
                self.assertIn(GATE_JOB, needs_of(body))
                self.assertIn(f"needs.{GATE_JOB}.result == 'success'", condition_of(body))

    def test_the_install_script_is_scanned_where_it_is_built(self) -> None:
        # deploy-install-script puts it live only after the release-wide gate
        # (test_every_job_that_publishes_requires_the_gate); the job that
        # builds it scans it before uploading it too.
        steps = steps_of(self.jobs["generate-install-script"])
        (index, scanned, step), = check_steps(steps)
        assert_unconditional(self, step, "generate-install-script")
        self.assertIn("dist", scanned)
        generated, uploaded = first(steps, r"bundle-install-script\.sh"), first(steps, r"actions/upload-artifact")
        self.assertTrue(generated is not None and uploaded is not None and generated < index < uploaded)


class OtherPublishingWorkflowsTest(unittest.TestCase):
    """Point 4: CI, the CodeTracer test kit and the public docs sync."""

    def only_check(self, workflow: str) -> tuple[list[str], int, list[str]]:
        (name, body), = [(n, b) for n, b in jobs(WORKFLOWS / workflow).items() if check_steps(steps_of(b))]
        steps = steps_of(body)
        (index, scanned, step), = check_steps(steps)
        assert_unconditional(self, step, f"{workflow} {name}")
        return steps, index, scanned

    def ci_checks(self) -> dict[str, tuple[list[str], int, list[str]]]:
        found = {}
        for name, body in jobs(WORKFLOWS / "ci.yml").items():
            steps = steps_of(body)
            for index, scanned, step in check_steps(steps):
                assert_unconditional(self, step, f"ci.yml {name}")
                found[name] = (steps, index, scanned)
        return found

    def test_ci_scans_the_ah_every_change_builds(self) -> None:
        (steps, index, scanned), = [c for c in self.ci_checks().values()
                                    if first(c[0], r"cargo build --release -p ah-cli") is not None]
        self.assertLess(first(steps, r"cargo build --release -p ah-cli"), index)
        self.assertTrue(any(arg.endswith('/release/ah"') or arg.endswith("/release/ah") for arg in scanned), scanned)

    def test_ci_scans_the_packages_it_builds_with_the_web_ui_and_electron_app(self) -> None:
        # The release ah above has no web UI bundle; the packages carry it.
        steps, index, scanned = self.ci_checks()["build-linux-packages"]
        for build in (r"just build-webui-csr-embed", r"just build-electron-linux-x64", r"just bundle-deb-all",
                      r"just bundle-rpm-all"):
            built = first(steps, build)
            self.assertTrue(built is not None and built < index, build)
        self.assertLessEqual({"dist/*.deb", "dist/*.rpm"}, set(scanned))
        upload = first(steps, r"actions/upload-artifact")
        self.assertTrue(upload is None or index < upload)

    def test_the_test_kit_is_scanned_before_upload(self) -> None:
        steps, index, scanned = self.only_check("ct-test-kit.yml")
        built, upload = first(steps, r"nix build .*ah-test-kit-tarball -o"), first(steps, r"upload-ct-test-kit")
        self.assertTrue(built is not None and upload is not None and built < index < upload)
        self.assertEqual(scanned, ["dist"])

    def test_the_public_docs_commit_carries_no_private_commit_message(self) -> None:
        # The private commit's message is not scanned, so it is not copied.
        self.assertNotIn("head_commit.message", (WORKFLOWS / "sync-docs.yml").read_text())

    def test_the_public_docs_are_scanned_before_they_are_pushed(self) -> None:
        steps, index, scanned = self.only_check("sync-docs.yml")
        synced, pushed = first(steps, r"rsync -av --delete"), first(steps, r"\bgit push\b")
        self.assertTrue(synced is not None and pushed is not None and synced < index < pushed)
        added = re.search(r"git add (.+)", steps[pushed]).group(1).split()
        for path in added:
            self.assertTrue(any(arg.strip('"').endswith("public/" + path.rstrip("/")) for arg in scanned),
                            f"{path} is pushed unscanned")


if __name__ == "__main__":
    unittest.main()
