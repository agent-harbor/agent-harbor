#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Every `ah` the release publishes is a release-channel build.

The nFPM packages (IS-M9), the portable x86_64 and aarch64 tarballs and the
musl static tarball.

specs/Local-State-Channels.md § "Build channels" (DBISO-AREQ1, DBISO-AREQ11):
a release build is a `release`-channel build. The `build-linux` job of
release.yml sets AH_BUILD_CHANNEL=release, but Nix builds do not see it: a
Nix output is `release` only if its derivation sets the channel itself, as
the `*-portable-release` outputs do. scripts/build-lightweight-packages.sh
built `.#ah-portable`, `.#ah-fs-snapshots-daemon-portable` and
`.#llm-api-proxy-portable` whatever the channel, so the `ah` of every
published .deb, .rpm, .apk and Arch package was a dev build
(issues/2026-11-13-the-published-linux-portable-ah-reports-version-dev-and-channel-dev-instead-of-the-release-version-and-channel.org).

Checked here:

1. build-lightweight-packages.sh selects its payload outputs from
   AH_BUILD_CHANNEL the way scripts/stage-electron-linux-portable-cli.sh
   does: unset or `dev` gives the `-portable` outputs, `release` gives
   `ah-portable-release`, `ah-fs-snapshots-daemon-portable-release` and
   `llm-api-proxy-portable-release` (oq, ah-mcp-connector and the
   AgentHarborFS, AI-tool and Appium payloads have no channel), and any
   other value is refused with exit 2 before anything is built. The
   script's own `--print-payload-attributes` mode is run for real; it
   prints the attributes and builds nothing.
2. In release.yml's build-linux, which sets AH_BUILD_CHANNEL=release, every
   nFPM package step runs before the WebUI embed step. The release outputs
   refuse to evaluate a dirty tree, and the embed's `git add --force`
   dirties it (release dry run 41732659870; nix/packages.nix
   releaseChannelEnv), so a package step after it would fail. Before the
   embed, the release `ah` embeds the WebUI the flake builds itself
   (nix/packages.nix webuiClientDir), as the Electron app's does.
3. The Justfile's bundle recipes call the script without setting
   AH_BUILD_CHANNEL, so the job's value reaches it.
4. The tarballs (release dry run 44977765846: the x86_64 portable, aarch64
   portable and musl `ah` all printed "ah 0.6.17-dev (channel dev, ...)").
   Each channel-bearing binary scripts/package-portable-linux-tarballs.sh
   copies (`ah`, `ah-fs-snapshots-daemon`, `llm-api-proxy`) comes from a
   `result-*` link that exactly one Justfile recipe produces, and that
   recipe builds through scripts/build-channel-output.sh, which selects the
   `-release` output from AH_BUILD_CHANNEL with the same
   scripts/lib/build-channel.sh as the nFPM script. Its
   `--print-attribute` mode is run for real. Each such `-release` output is
   exported by nix/packages.nix.
5. In both tarball jobs (build-linux, build-portable-linux-aarch64), which
   set AH_BUILD_CHANNEL=release, every step running such a recipe precedes
   any WebUI embed step (the dirty-tree refusal of point 2), and after the
   tarballs are packaged a step runs scripts/check_tarball_ah_channel.py on
   each, which refuses a tarball whose `ah --version` does not report
   `channel release`. That check is run here on real tarballs.
6. Every job that packages a Linux portable tarball runs
   scripts/assert-ah-webui-embedded.sh on the `ah` that tarball ships (the
   `result-*` link the tarball script copies `ah` from), after the step that
   builds it and before upload. The release `ah` embeds the WebUI Nix builds
   itself, so a broken or fallback embed on one architecture (aarch64-linux
   had no such check) would otherwise ship unnoticed. TARBALL_JOBS is itself
   checked against the jobs that package a tarball.

Mock justification: in point 5 the tarballs' `ah` is a script that prints a
version line, because the real one needs the multi-hour Nix build; the
check extracts and runs it exactly as it would the real binary. Everything
else runs unchanged (the attribute modes stop before Nix), and the workflow,
Justfile, tarball script and flake are the real files.
"""

from __future__ import annotations

import io
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/build-lightweight-packages.sh"
WORKFLOW = ROOT / ".github/workflows/release.yml"
CHANNELLED = ("ah", "ah-fs-snapshots-daemon", "llm-api-proxy")
UNCHANNELLED = {
    "agentharborfs-fuse": "agentharborfs-fuse-portable",
    "agentharborfs-daemon": "agentharborfs-daemon-portable",
    "agentharborfs-interpose-shim": "agentharborfs-interpose-shim-portable",
    "oq": "oq-portable",
    "ah-mcp-connector": "ah-mcp-connector-portable",
    "ai-coding-agents": "ai-coding-agents-portable",
}
# The steps that build an nFPM package: `just bundle-<format>[-fs]` and
# `just bundle-ai-tools-<format>`, not the Nix bundler's `bundle-*-nix`.
NFPM_STEP = re.compile(r"\bjust bundle-(?:(?:deb|rpm|apk|archlinux)(?:-fs)?|ai-tools-(?:deb|rpm|apk|arch))\s*$",
                       re.M)
EMBED_STEP = re.compile(r"\bjust build-webui-csr-embed\s*$", re.M)
CHANNEL_OUTPUT_SCRIPT = ROOT / "scripts/build-channel-output.sh"
TARBALL_SCRIPT = ROOT / "scripts/package-portable-linux-tarballs.sh"
TARBALL_CHECK = ROOT / "scripts/check_tarball_ah_channel.py"
FLAKE_PACKAGES = ROOT / "nix/packages.nix"
# The jobs that package Linux tarballs, and the links each must build. The
# aarch64 job packages no musl static tarball (package-portable-linux-
# tarballs.sh skips it when result-ah-musl is absent).
TARBALL_JOBS = {
    "build-linux": {"result-ah-portable", "result-ah-fs-snapshots-daemon-portable",
                    "result-llm-api-proxy-portable", "result-ah-musl"},
    "build-portable-linux-aarch64": {"result-ah-portable", "result-ah-fs-snapshots-daemon-portable",
                                     "result-llm-api-proxy-portable"},
}


def attributes(channel: str | None) -> subprocess.CompletedProcess[str]:
    environment = {key: value for key, value in os.environ.items() if key != "AH_BUILD_CHANNEL"}
    if channel is not None:
        environment["AH_BUILD_CHANNEL"] = channel
    return subprocess.run(["bash", str(SCRIPT), "--print-payload-attributes"], capture_output=True, text=True,
                          env=environment, cwd=ROOT)


def job_steps(job: str) -> tuple[str, list[str]]:
    """A release.yml job's header and its steps' texts, in order."""
    text = WORKFLOW.read_text()
    match = re.search(rf"^  {re.escape(job)}:\n(?P<body>.*?)(?=^  [a-z0-9-]+:\n)", text, re.M | re.S)
    assert match, f"release.yml has no {job} job"
    body = match.group("body")
    header, _, steps = body.partition("\n    steps:\n")
    return header, re.split(r"^      - ", steps, flags=re.M)[1:]


def tarball_job_names() -> set[str]:
    """The release.yml jobs that package Linux portable tarballs."""
    text = WORKFLOW.read_text()
    jobs = re.split(r"^  ([a-z0-9-]+):\n", text.partition("\njobs:\n")[2], flags=re.M)[1:]
    return {name for name, body in zip(jobs[::2], jobs[1::2]) if "just package-portable-linux-tarballs" in body}


def portable_tarball_ah() -> str:
    """The path of the `ah` the portable tarball ships, as the tarball script copies it."""
    copies = re.findall(r'^cp -L (result-[a-z0-9-]+)/bin/ah "\$\{portable_dir\}/bin/"$', TARBALL_SCRIPT.read_text(),
                        re.M)
    assert len(copies) == 1, copies
    return f"{copies[0]}/bin/ah"


def build_linux_steps() -> tuple[str, list[str]]:
    """build-linux's job header and its steps' texts, in order."""
    return job_steps("build-linux")


def justfile_recipes() -> dict[str, str]:
    """Each Justfile recipe's name and body."""
    justfile = (ROOT / "Justfile").read_text()
    return {name: body for name, body in re.findall(r"^([a-z0-9-]+)(?: [^\n:]*)?:[^\n]*\n((?:    .*\n)+)",
                                                     justfile, re.M)}


def channelled_tarball_links() -> set[str]:
    """The `result-*` links the tarball script copies a channel-bearing binary from."""
    copies = re.findall(r"cp -L (result-[a-z0-9-]+)/bin/([a-z0-9-]+) ", TARBALL_SCRIPT.read_text())
    links = {link for link, binary in copies if binary in CHANNELLED}
    # Vacuity guard: ah twice (portable, musl), the daemon and the proxy.
    assert {binary for _, binary in copies} >= set(CHANNELLED) and len(links) == 4, copies
    return links


def producer(link: str) -> tuple[str, str]:
    """The one recipe that builds `link`, and the base flake attribute it passes the channel script."""
    producers = {name: body for name, body in justfile_recipes().items()
                 if re.search(rf"(?:-o|--out-link)? \"?{re.escape(link)}\"?\s*$", body, re.M)}
    assert len(producers) == 1, f"{link}: expected one producing recipe, found {sorted(producers)}"
    (name, body), = producers.items()
    match = re.search(rf"scripts/build-channel-output\.sh ([a-z0-9-]+) \"?{re.escape(link)}\"?\s*$", body, re.M)
    assert match, f"recipe {name} builds {link} without scripts/build-channel-output.sh:\n{body}"
    return name, match.group(1)


def channel_output(channel: str | None, *arguments: str) -> subprocess.CompletedProcess[str]:
    environment = {key: value for key, value in os.environ.items() if key != "AH_BUILD_CHANNEL"}
    if channel is not None:
        environment["AH_BUILD_CHANNEL"] = channel
    return subprocess.run(["bash", str(CHANNEL_OUTPUT_SCRIPT), *arguments], capture_output=True, text=True,
                          env=environment, cwd=ROOT)


class PayloadChannelTest(unittest.TestCase):
    def selection(self, channel: str | None) -> dict[str, str]:
        result = attributes(channel)
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [line.split("\t") for line in result.stdout.splitlines() if line]
        self.assertTrue(rows and all(len(row) == 2 for row in rows), result.stdout)
        return dict(rows)

    def test_dev_and_unset_select_the_dev_outputs(self) -> None:
        for channel in (None, "dev"):
            with self.subTest(channel=channel):
                self.assertEqual(self.selection(channel),
                                 {**{binary: f"{binary}-portable" for binary in CHANNELLED}, **UNCHANNELLED})

    def test_release_selects_the_release_outputs(self) -> None:
        self.assertEqual(self.selection("release"),
                         {**{binary: f"{binary}-portable-release" for binary in CHANNELLED}, **UNCHANNELLED})

    def test_an_unknown_channel_is_refused(self) -> None:
        result = attributes("nightly")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("Unsupported AH_BUILD_CHANNEL: nightly", result.stderr)


class ReleaseWorkflowTest(unittest.TestCase):
    def test_build_linux_packages_before_the_webui_embed(self) -> None:
        header, steps = build_linux_steps()
        self.assertRegex(header, r"(?m)^      AH_BUILD_CHANNEL: release$")
        nfpm = [index for index, step in enumerate(steps) if NFPM_STEP.search(step)]
        embed = [index for index, step in enumerate(steps) if EMBED_STEP.search(step)]
        # Vacuity guard: 3 packages (fs, ai-tools, agent-harbor) x 4 formats;
        # the CLI-only agent-harbor-cli is retired (BPP-M2p).
        self.assertEqual(len(nfpm), 12, nfpm)
        self.assertEqual(len(embed), 1, embed)
        late = [steps[index].splitlines()[0] for index in nfpm if index > embed[0]]
        self.assertEqual(late, [], "nFPM package steps after the WebUI embed evaluate the release outputs "
                                   "against a dirty tree")

    def test_bundle_recipes_pass_the_channel_through(self) -> None:
        justfile = (ROOT / "Justfile").read_text()
        recipes = re.findall(r"^(bundle-[a-z-]+):\n((?:    .*\n)+)", justfile, re.M)
        lightweight = {name: body for name, body in recipes if "build-lightweight-packages.sh" in body}
        self.assertGreaterEqual(len(lightweight), 12, sorted(lightweight))
        for name, body in lightweight.items():
            self.assertNotIn("AH_BUILD_CHANNEL", body, name)


class MacosFirstLaunchLogTest(unittest.TestCase):
    """NT1: the macOS WebUI check keeps the unified log of the first launch.

    scripts/assert-ah-webui-embedded.sh captures it on macOS (tests/assert-
    webui-sh-test cases 9-12); the release job must also keep it as an
    artifact, uploaded even when the check fails, because a failing first
    launch is the case it explains
    (issues/2026-11-22-the-macos-release-webui-check-counts-a-slow-first-launch-and-hides-the-servers-log.org).
    """

    def test_the_macos_webui_step_saves_and_uploads_the_first_launch_log(self) -> None:
        _, steps = job_steps("build-macos")
        checks = [index for index, step in enumerate(steps)
                  if step.startswith("name: Verify macOS ah serves the embedded WebUI")]
        self.assertEqual(len(checks), 1, "vacuity guard: the macOS WebUI step is found")
        step = steps[checks[0]]
        self.assertIn("./scripts/assert-ah-webui-embedded.sh", step)
        saved = re.search(r"AH_WEBUI_FIRST_LAUNCH_LOG_FILE: (\S+)", step)
        self.assertIsNotNone(saved, "the step does not save the capture (AH_WEBUI_FIRST_LAUNCH_LOG_FILE)")
        self.assertNotIn("AH_WEBUI_FIRST_LAUNCH_LOG: ", step, "the step overrides the macOS default capture")
        uploads = [later for later in steps[checks[0] + 1:]
                   if "actions/upload-artifact" in later and saved.group(1) in later]
        self.assertEqual(len(uploads), 1, f"no upload-artifact step uploads {saved.group(1)}")
        self.assertRegex(uploads[0], r"(?m)^        if: always\(\)$")
        self.assertRegex(uploads[0], r"(?m)^          if-no-files-found: (warn|ignore)$")


class MacosWebuiChecksTheBuildTest(unittest.TestCase):
    """The macOS WebUI check tests the build, not an app installed on the runner.

    Release dry run 49976735281: on m3, `ah server start` of the CLI under test
    re-execed into /Applications/Agent Harbor.app's older CLI (the daemon never
    displaces the bundle, crates/ah-server/src/exec_handover.rs), which failed
    on `--no-acp`. The step points the bundle lookup at an empty directory of
    its own (AH_TEST_EXEC_HANDOVER_APP_BUNDLE_DIRS, read only by that redirect)
    and requires the server to report the workspace version
    (AH_WEBUI_EXPECT_VERSION, tests/assert-webui-sh-test cases 13-15), so a
    redirect can never pass silently.
    """

    def test_the_macos_webui_step_isolates_the_bundle_and_expects_the_version(self) -> None:
        _, steps = job_steps("build-macos")
        checks = [step for step in steps if step.startswith("name: Verify macOS ah serves the embedded WebUI")]
        self.assertEqual(len(checks), 1, "vacuity guard: the macOS WebUI step is found")
        step = checks[0]
        self.assertRegex(step, r'AH_TEST_EXEC_HANDOVER_APP_BUNDLE_DIRS="\$\(mktemp -d\)"',
                         "the step does not point the app-bundle lookup at an empty directory of its own")
        self.assertRegex(step, r"AH_WEBUI_EXPECT_VERSION=", "the step does not require the build's version")
        self.assertIn("workspace.package", step, "the expected version is not read from [workspace.package]")
        # The step's own extraction, run on this checkout, yields the workspace version.
        extract = re.search(r'AH_WEBUI_EXPECT_VERSION="\$\((.+)\)" \\$', step, re.M)
        self.assertIsNotNone(extract, "the expected version is not a command substitution")
        got = subprocess.run(["bash", "-c", extract.group(1)], cwd=ROOT, capture_output=True, text=True, check=True)
        cargo = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
        self.assertEqual(got.stdout.strip(), cargo)


class TarballChannelTest(unittest.TestCase):
    """Points 4 and 5: the portable and musl tarballs."""

    def test_each_channelled_tarball_binary_is_built_through_the_channel_script(self) -> None:
        for link in sorted(channelled_tarball_links()):
            with self.subTest(link=link):
                _, attribute = producer(link)
                for channel in (None, "dev"):
                    result = channel_output(channel, "--print-attribute", attribute)
                    self.assertEqual((result.returncode, result.stdout), (0, f"{attribute}\n"), result.stderr)
                result = channel_output("release", "--print-attribute", attribute)
                self.assertEqual((result.returncode, result.stdout), (0, f"{attribute}-release\n"), result.stderr)

    def test_the_channel_script_refuses_an_unknown_channel(self) -> None:
        result = channel_output("nightly", "--print-attribute", "ah-portable")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("Unsupported AH_BUILD_CHANNEL: nightly", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_the_flake_exports_each_release_output(self) -> None:
        flake = FLAKE_PACKAGES.read_text()
        for link in sorted(channelled_tarball_links()):
            _, attribute = producer(link)
            with self.subTest(attribute=attribute):
                self.assertRegex(flake, rf"(?m)^\s+{re.escape(attribute)}-release =")
                self.assertRegex(flake, rf"(?m)^\s+inherit {re.escape(attribute)}-release;$")

    def test_tarball_jobs_build_release_outputs_before_any_webui_embed(self) -> None:
        for job, links in TARBALL_JOBS.items():
            with self.subTest(job=job):
                header, steps = job_steps(job)
                self.assertRegex(header, r"(?m)^      AH_BUILD_CHANNEL: release$")
                recipes = {producer(link)[0] for link in links}
                builds = [index for index, step in enumerate(steps)
                          if any(re.search(rf"\bjust {re.escape(recipe)}\s*$", step, re.M) for recipe in recipes)]
                # Vacuity guard: one step per recipe.
                self.assertEqual(len(builds), len(recipes), (job, sorted(recipes)))
                embed = [index for index, step in enumerate(steps) if EMBED_STEP.search(step)]
                late = [steps[index].splitlines()[0] for index in builds if embed and index > embed[0]]
                self.assertEqual(late, [], f"{job}: release-channel tarball builds after the WebUI embed "
                                           "evaluate the release outputs against a dirty tree")

    def test_tarball_jobs_refuse_a_dev_channel_ah_before_upload(self) -> None:
        for job, links in TARBALL_JOBS.items():
            with self.subTest(job=job):
                _, steps = job_steps(job)
                package = [index for index, step in enumerate(steps) if "just package-portable-linux-tarballs" in step]
                upload = [index for index, step in enumerate(steps) if "actions/upload-artifact" in step]
                checks = [index for index, step in enumerate(steps)
                          if re.search(r"\bjust check-tarball-ah-channel release\s", step)]
                self.assertEqual(len(package), 1, job)
                self.assertEqual(len(checks), 1, f"{job}: no `just check-tarball-ah-channel release` step")
                self.assertTrue(package[0] < checks[0] < min(upload), (job, package, checks, upload))
                step = steps[checks[0]]
                self.assertIn("agent-harbor-portable-", step)
                self.assertEqual("agent-harbor-static-" in step, "result-ah-musl" in links, step)

    def test_tarball_jobs_are_the_jobs_that_package_a_tarball(self) -> None:
        self.assertEqual(tarball_job_names(), set(TARBALL_JOBS))

    def test_tarball_jobs_verify_their_own_ah_serves_the_embedded_webui(self) -> None:
        """Point 6: each job runs the WebUI check on the `ah` it ships, before upload."""
        ah = portable_tarball_ah()
        recipe, _ = producer(ah.partition("/")[0])
        for job in sorted(tarball_job_names()):
            with self.subTest(job=job):
                _, steps = job_steps(job)
                build = [index for index, step in enumerate(steps)
                         if re.search(rf"\bjust {re.escape(recipe)}\s*$", step, re.M)]
                upload = [index for index, step in enumerate(steps) if "actions/upload-artifact" in step]
                checks = [(index, match.group(1)) for index, step in enumerate(steps)
                          for match in re.finditer(r"\./scripts/assert-ah-webui-embedded\.sh (\S+)\s*$", step, re.M)]
                self.assertEqual(len(build), 1, (job, recipe))
                self.assertEqual(len(checks), 1, f"{job}: no `./scripts/assert-ah-webui-embedded.sh` step")
                (index, binary), = checks
                self.assertEqual(binary, ah, f"{job}: the WebUI check runs on {binary}, not the shipped {ah}")
                self.assertTrue(upload and build[0] < index < min(upload), (job, build, index, upload))


def tarball(directory: Path, name: str, ah: str | None) -> Path:
    """A tarball shaped like package-portable-linux-tarballs.sh's, whose bin/ah is the script `ah`."""
    path = directory / name
    with tarfile.open(path, "w:gz") as archive:
        top = tarfile.TarInfo("agent-harbor-portable-x86_64-linux")
        top.type, top.mode = tarfile.DIRTYPE, 0o755
        archive.addfile(top)
        if ah is not None:
            data = ah.encode()
            member = tarfile.TarInfo("agent-harbor-portable-x86_64-linux/bin/ah")
            member.size, member.mode = len(data), 0o755
            archive.addfile(member, io.BytesIO(data))
    return path


class TarballCheckTest(unittest.TestCase):
    """The release-time check of point 5, run as release.yml runs it."""

    def run_check(self, *tarballs: Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(TARBALL_CHECK), "--channel", "release",
                               *map(str, tarballs)], capture_output=True, text=True, timeout=120)

    def test_a_release_ah_passes_and_a_dev_ah_is_refused(self) -> None:
        with tempfile.TemporaryDirectory(prefix="tarball-ah-channel-") as temporary:
            directory = Path(temporary)
            release = tarball(directory, "release.tar.gz", "#!/bin/sh\necho 'ah 0.6.17 (channel release)'\n")
            dev = tarball(directory, "dev.tar.gz",
                          "#!/bin/sh\necho 'ah 0.6.17-dev (channel dev, checkout 084f50e9d704)'\n")
            failing = tarball(directory, "failing.tar.gz", "#!/bin/sh\necho 'channel release'; exit 3\n")
            missing = tarball(directory, "missing.tar.gz", None)

            result = self.run_check(release)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("release.tar.gz", result.stdout)

            result = self.run_check(release, dev, failing, missing)
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("dev.tar.gz", result.stderr)
            self.assertIn("ah 0.6.17-dev (channel dev, checkout 084f50e9d704)", result.stderr)
            self.assertIn("failing.tar.gz", result.stderr)
            self.assertIn("exit 3", result.stderr)
            self.assertIn("missing.tar.gz", result.stderr)
            self.assertNotIn("release.tar.gz", result.stderr)


APP_CLI = ("ah", "ah-fs-snapshots-daemon", "llm-api-proxy", "oq", "ah-mcp-connector")
STAGE_ELECTRON_CLI = ROOT / "scripts/stage-electron-linux-portable-cli.sh"


def payload_sources(payload_dir: Path | None) -> subprocess.CompletedProcess[str]:
    environment = {key: value for key, value in os.environ.items() if key != "AH_CLI_PAYLOAD_DIR"}
    environment["AH_BUILD_CHANNEL"] = "release"
    if payload_dir is not None:
        environment["AH_CLI_PAYLOAD_DIR"] = str(payload_dir)
    return subprocess.run(["bash", str(SCRIPT), "--print-payload-sources"], capture_output=True, text=True,
                          env=environment, cwd=ROOT)


class AppCliPayloadTest(unittest.TestCase):
    """The unified packages take the Electron app's CLI instead of building it.

    v0.6.18's "Check the unified packages carry the Electron x64 app" failed:
    build-linux built ah-portable-release itself and got other bytes than the
    app's (issues/2026-12-07-ah-portable-release-is-not-byte-reproducible.org).
    With AH_CLI_PAYLOAD_DIR set, the script's real `--print-payload-sources`
    mode shows where each payload comes from; the packaging path calls the
    same `payload_source`.
    """

    def setUp(self) -> None:
        self.directory = Path(tempfile.mkdtemp(prefix="app-cli-payloads-"))
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", "--", str(self.directory)], check=False))
        for name in APP_CLI:
            path = self.directory / name
            path.write_text("#!/bin/sh\n")
            path.chmod(0o755)

    def rows(self, result: subprocess.CompletedProcess[str]) -> dict[str, tuple[str, str]]:
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [line.split("\t") for line in result.stdout.splitlines() if line]
        self.assertTrue(rows and all(len(row) == 3 for row in rows), result.stdout)
        return {row[0]: (row[1], row[2]) for row in rows}

    def test_the_app_cli_comes_from_the_directory_and_the_rest_from_nix(self) -> None:
        rows = self.rows(payload_sources(self.directory))
        for name in APP_CLI:
            self.assertEqual(rows[name], ("dir", str(self.directory / name)))
        self.assertEqual({name: source for name, source in rows.items() if name not in APP_CLI},
                         {name: ("nix", attribute) for name, attribute in UNCHANNELLED.items() if name not in APP_CLI})

    def test_without_the_directory_every_payload_is_built(self) -> None:
        rows = self.rows(payload_sources(None))
        self.assertEqual({kind for kind, _ in rows.values()}, {"nix"})
        self.assertEqual(rows["ah"], ("nix", "ah-portable-release"))

    def test_a_directory_lacking_one_binary_is_refused_not_built(self) -> None:
        for name, damage in (("oq", "missing"), ("ah", "symlink"), ("llm-api-proxy", "not executable")):
            with self.subTest(name=name, damage=damage):
                path = self.directory / name
                path.unlink()
                if damage == "symlink":
                    path.symlink_to(self.directory / "oq.real")
                    (self.directory / "oq.real").write_text("#!/bin/sh\n")
                    (self.directory / "oq.real").chmod(0o755)
                elif damage == "not executable":
                    path.write_text("#!/bin/sh\n")
                result = payload_sources(self.directory)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(f"has no executable regular file {name}", result.stderr)
                path.unlink(missing_ok=True)
                path.write_text("#!/bin/sh\n")
                path.chmod(0o755)

    def test_the_list_is_the_cli_the_app_carries(self) -> None:
        staged = re.search(r"^binaries=\(([^)]*)\)$", STAGE_ELECTRON_CLI.read_text(), re.M)
        listed = re.search(r'^APP_CLI_PAYLOADS="([^"]*)"$', SCRIPT.read_text(), re.M)
        self.assertTrue(staged and listed)
        self.assertEqual(sorted(staged.group(1).split()), sorted(APP_CLI))
        self.assertEqual(sorted(listed.group(1).split()), sorted(APP_CLI))

    def test_build_linux_hands_the_checked_app_cli_to_every_nfpm_step(self) -> None:
        _, steps = build_linux_steps()
        unpacks = [index for index, step in enumerate(steps) if "just unpack-electron-linux-x64-app" in step]
        self.assertEqual(len(unpacks), 1, "build-linux must unpack the app exactly once")
        unpack = steps[unpacks[0]]
        match = re.search(r'just unpack-electron-linux-x64-app "[^"]+" "(?P<cli>[^"]+)"', unpack)
        self.assertTrue(match, f"the unpack step extracts no CLI directory:\n{unpack}")
        self.assertIn(f'echo "AH_CLI_PAYLOAD_DIR={match.group("cli")}" >> "${{GITHUB_ENV}}"', unpack)
        nfpm = [index for index, step in enumerate(steps) if NFPM_STEP.search(step)]
        self.assertTrue(nfpm)
        self.assertLess(unpacks[0], min(nfpm))
        for step in steps:
            self.assertNotRegex(step, r"AH_CLI_PAYLOAD_DIR\s*[:=]\s*['\"]?\s*$",
                                "a later step clears AH_CLI_PAYLOAD_DIR")


if __name__ == "__main__":
    unittest.main()
