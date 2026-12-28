#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The native-package upgrade harnesses install agent-harbor, not agent-harbor-cli (BPP-M2p).

specs/Packaging.md § Package Hierarchy (PKG-AREQ10, approved by Zahary
Karadjov, 2026-11-21, amended: agent-harbor-cli removed at once): the
CLI-only `agent-harbor-cli` is retired, and `agent-harbor` carries `ah` and
its activation, depending on `agent-harbor-fs` and `agent-harbor-ai-tools`
of its own version. The opt-in harnesses in tests/native-linux-package-upgrade/
(Docker and Incus, apt, dnf, apk and pacman, upgrade and rollback) and the
package install checks (scripts/verify-*-install.sh,
scripts/lib/verify-installed-cli.sh) used `agent-harbor-cli` as the light
package at version N and N+1 (BPP-M2p deliverable "Tests that used
agent-harbor-cli as the light N/N+1 package ... move to agent-harbor-fs plus
a stub-Electron agent-harbor").

The static cases read the harnesses: none builds, installs, queries or
documents `agent-harbor-cli`; every runner builds the three packages at both
versions through nfpm-package-set.py; every guest driver installs
`agent-harbor` with both components. The build case expands each config the
way the runners do, for all four packagers, and builds it with nFPM from a
staging directory that holds only the four binaries the runners stage: the
stand-ins fill the rest, `agent-harbor` depends on its components at its own
version, and no distribution dependency is left but tmux and fuse3.

Mock justification: the build case's four staged binaries are stand-in
files, as in the other nFPM tests (tests/lib/nfpm_packages.py); what is under
test is the harness wiring and the expanded configs, which are real.
"""

from __future__ import annotations

import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HARNESS_DIR = ROOT / "tests/native-linux-package-upgrade"
sys.path.insert(0, str(ROOT / "tests/lib"))
from nfpm_packages import PACKAGERS, build, pkginfo, require_tools, run  # noqa: E402

RETIRED = "agent-harbor-cli"
PACKAGE_SET = ("agent-harbor-fs", "agent-harbor-ai-tools", "agent-harbor")
# The files of part 6: the harnesses, their design notes, and the package
# install checks.
HARNESS_FILES = sorted([*HARNESS_DIR.glob("*.sh"), *HARNESS_DIR.glob("*.md"), *HARNESS_DIR.glob("*.py"),
                        *(ROOT / "scripts").glob("verify-*-install.sh"),
                        ROOT / "scripts/lib/verify-installed-cli.sh"])
RUNNERS = sorted(HARNESS_DIR.glob("run-*upgrade-test.sh"))
DRIVERS = sorted(HARNESS_DIR.glob("guest-*-driver.sh"))
# How each guest driver names the agent-harbor package file without matching
# agent-harbor-fs or agent-harbor-ai-tools.
FILE_GLOB = {"deb": "agent-harbor_*.deb", "rpm": "agent-harbor-[0-9]*.rpm",
             "pacman": "agent-harbor-[0-9]*.pkg.tar.zst", "apk": "agent-harbor_*.apk"}
PACKAGERS_INCUS = ("deb", "rpm", "apk", "pacman")
SETUP = ("expand", "0.0.100")


def call_function(script: Path, names: list[str], command: str, prelude: str = "",
                  **env: str) -> subprocess.CompletedProcess[str]:
    """Run `command` with the named functions of `script`, and nothing else of it."""
    text = script.read_text()
    # A here-document may have a closing brace of its own at the start of a line;
    # only the function's is followed by an empty line, a command or the end.
    body = "\n".join(re.search(rf"(?ms)^{name}\(\) \{{\n.*?^\}}$(?=\n\n|\ntrap |\n?\Z)", text)[0] for name in names)
    return subprocess.run(["bash", "-euo", "pipefail", "-c", f"{body}\n{prelude}\n{command}"],
                          capture_output=True, text=True, timeout=60, env={**os.environ, **env})


class HarnessWiringTest(unittest.TestCase):
    def test_the_file_lists_are_not_empty(self) -> None:
        self.assertGreaterEqual(len(RUNNERS), 24)
        self.assertGreaterEqual(len(DRIVERS), 16)

    def test_no_harness_names_the_retired_package(self) -> None:
        offenders = [f"{path.relative_to(ROOT)}:{number}"
                     for path in HARNESS_FILES
                     for number, line in enumerate(path.read_text().splitlines(), 1) if RETIRED in line]
        self.assertEqual(offenders, [], f"{RETIRED} is retired (PKG-AREQ10)")

    def test_every_runner_builds_the_package_set_at_both_versions(self) -> None:
        for runner in RUNNERS:
            text = runner.read_text()
            with self.subTest(runner=runner.name):
                self.assertIn('"$SCRIPT_DIR/nfpm-package-set.py" expand', text)
                self.assertNotIn("sed -e \"s|\\${VERSION}", text)
                for package in PACKAGE_SET:
                    for version in ("VERSION_N", "VERSION_N_PLUS_ONE"):
                        self.assertRegex(text, rf'build_package {package} "\${version}"')

    def test_every_driver_installs_agent_harbor_with_both_components(self) -> None:
        for driver in DRIVERS:
            family = driver.name.split("-")[1]
            text = driver.read_text()
            with self.subTest(driver=driver.name):
                self.assertIn(FILE_GLOB[family], text)
                for component in PACKAGE_SET[:2]:
                    self.assertIn(f"/{component}", text)
                # Every install list that names agent-harbor names both
                # components with it: agent-harbor depends on them at its own
                # version, and the guests resolve them from the files given.
                for block in re.findall(r'(?:(?:^ *"\$PACKAGES_DIR/[^\n]*\n)+)', text, re.M):
                    if FILE_GLOB[family] in block:
                        for component in PACKAGE_SET[:2]:
                            self.assertIn(f"/{component}", block, block)


class DriverDaemonTest(unittest.TestCase):
    """Every guest driver tests one daemon, and keeps what explains a failure.

    A recorder that is not told the daemon's PID file starts a daemon of its
    own beside the one under test, and the hand-over then fails.
    """

    def test_the_recorder_and_the_test_use_the_same_daemon(self) -> None:
        self.assertEqual(len(DRIVERS), 16)
        for driver in DRIVERS:
            with self.subTest(driver=driver.name):
                text = driver.read_text()
                self.assertRegex(text, r"(?m)^PID_FILE=.*/server\.pid\"?$")
                self.assertIn('\nexport AH_DAEMON_PID_FILE="$PID_FILE"\n', text)
                self.assertIn('\nexport AH_DAEMON_CONTROL_SOCK="$CONTROL_SOCK"\n', text)

    def test_the_daemons_version_is_read_from_its_runtime_root(self) -> None:
        identity = "0.6.28-dev|bin:/var/lib/agent-harbor/versions/0.0.101/bin/ah:1:2:3"
        with tempfile.TemporaryDirectory(prefix="driver-pid-") as tmp:
            pid_file = Path(tmp) / "server.pid"
            pid_file.write_text(json.dumps({"pid": 1, "version": identity,
                                            "runtime_root": "/var/lib/agent-harbor/versions/0.0.101"}))
            for driver in DRIVERS:
                with self.subTest(driver=driver.name):
                    self.assertNotIn("jq -r '.version // empty' \"$PID_FILE\"", driver.read_text())
                    result = call_function(driver, ["daemon_runtime_version"], "daemon_runtime_version",
                                           PID_FILE=str(pid_file), ACTIVATION_STORE="/var/lib/agent-harbor")
                    self.assertEqual(result.stdout.strip(), "0.0.101", result.stderr)

    def test_the_daemon_logs_are_kept(self) -> None:
        for driver in DRIVERS:
            with self.subTest(driver=driver.name), tempfile.TemporaryDirectory(prefix="driver-logs-") as tmp:
                home, other, evidence = (Path(tmp) / n for n in ("home", "other", "evidence"))
                for directory in (home, other, evidence):
                    directory.mkdir()
                (home / "daemon.log").write_text("from home")
                (other / "daemon.log").write_text("from the default place")
                (other / "server.pid.handover").write_text("{}")
                call_function(driver, ["copy_daemon_logs"], "copy_daemon_logs", AH_HOME=str(home),
                              PID_FILE=str(other / "server.pid"), EVIDENCE_DIR=str(evidence))
                self.assertEqual((evidence / "daemon-logs/home/daemon.log.txt").read_text(), "from home")
                self.assertEqual((evidence / "daemon-logs/pid-file-dir/daemon.log.txt").read_text(),
                                 "from the default place")
                self.assertTrue((evidence / "daemon-logs/pid-file-dir/server.pid.handover.txt").exists())
                snapshot = driver.read_text().split("copy_evidence_snapshot() {", 1)[1].split("\n}\n", 1)[0]
                self.assertIn("copy_daemon_logs", snapshot)

    def test_the_apk_drivers_keep_the_log_of_a_daemon_started_by_a_package_script(self) -> None:
        # apk runs package scripts without AH_HOME, so that daemon logs in its
        # standard place, which is not beside its PID file.
        drivers = [driver for driver in DRIVERS if driver.name.startswith("guest-apk-")]
        self.assertEqual(len(drivers), 4)
        for driver in drivers:
            with self.subTest(driver=driver.name), tempfile.TemporaryDirectory(prefix="driver-logs-") as tmp:
                standard, evidence = Path(tmp) / "standard", Path(tmp) / "evidence"
                standard.mkdir()
                evidence.mkdir()
                (standard / "daemon.log").write_text("from the package script")
                call_function(driver, ["copy_daemon_logs"], "copy_daemon_logs", AH_HOME=f"{tmp}/none",
                              PID_FILE=f"{tmp}/none/server.pid", SCRIPTLET_LOG_DIR=str(standard),
                              EVIDENCE_DIR=str(evidence))
                self.assertEqual((evidence / "daemon-logs/scriptlet/daemon.log.txt").read_text(),
                                 "from the package script")
                self.assertIn('SCRIPTLET_LOG_DIR=/root/.local/share/agent-harbor\n', driver.read_text())

    def test_the_apk_rollback_drivers_accept_only_the_failure_they_induce(self) -> None:
        def refusal(reference: str) -> str:
            return (f"Error: live runner reference {reference} declares unsupported protocol version 0; "
                    "supported range is 1..=2\n")

        cases = {
            "the refusal of this runner": (refusal("runner-ours-1"), True, 0, ""),
            "the live runner ended": (refusal("runner-ours-1"), True, 1, "ended unsupported runner"),
            "another cause": ("Error: address in use\n", True, 1, "was not refused because of runner"),
            "another runner": (refusal("runner-other-2"), True, 1, "was not refused because of runner"),
            "the live runner's reference removed": (refusal("runner-ours-1"), False, 1,
                                                    "removed a live runner's reference"),
        }
        drivers = [driver for driver in DRIVERS if driver.name.startswith("guest-apk-") and
                   driver.name.endswith("rollback-upgrade-driver.sh")]
        self.assertEqual(len(drivers), 2)
        for driver in drivers:
            for name, (log, keep, status, message) in cases.items():
                with self.subTest(driver=driver.name, case=name), tempfile.TemporaryDirectory() as tmp:
                    evidence, reference = Path(tmp) / "evidence", Path(tmp) / "runner-ours-1.json"
                    (evidence / "daemon-logs/pid-file-dir").mkdir(parents=True)
                    (evidence / "daemon-logs/pid-file-dir/server.pid.handover.txt").write_text(log)
                    for stream in ("stdout", "stderr"):
                        (evidence / f"apk-upgrade-fault.{stream}.log").write_text("script exited with error 1\n")
                    text = json.dumps({"reference_id": "runner-ours-1"})
                    (evidence / "unsupported-runner-live-reference-before-fault.json").write_text(text)
                    if keep:
                        reference.write_text(text)
                    pid = os.getpid()
                    if name == "the live runner ended":
                        ended = subprocess.Popen(["true"])
                        ended.wait()
                        pid = ended.pid
                    result = call_function(
                        driver, ["fail", "assert_unsupported_runner_refusal"], "assert_unsupported_runner_refusal",
                        EVIDENCE_DIR=str(evidence), UNSUPPORTED_RUNNER_PROTOCOL_VERSION="0",
                        unsupported_reference_path=str(reference), unsupported_runner_pid=str(pid))
                    self.assertEqual(result.returncode, status, result.stderr)
                    self.assertIn(message, result.stderr)

    def test_the_apk_rollback_drivers_see_that_the_blocking_runner_has_ended(self) -> None:
        drivers = [driver for driver in DRIVERS if driver.name.startswith("guest-apk-") and
                   driver.name.endswith("rollback-upgrade-driver.sh")]
        self.assertEqual(len(drivers), 2)
        for driver in drivers:
            for state, status in (("ended, not yet collected", 0), ("still running", 1)):
                with self.subTest(driver=driver.name, state=state), tempfile.TemporaryDirectory() as tmp:
                    # A zombie until this test collects it: its status file still exists.
                    runner = subprocess.Popen(["true"] if status == 0 else ["sleep", "30"])
                    try:
                        if status == 0:
                            os.waitid(os.P_PID, runner.pid, os.WEXITED | os.WNOWAIT)
                        result = call_function(
                            driver, ["fail", "end_unsupported_runner"], "end_unsupported_runner",
                            prelude="sleep() { :; }", EVIDENCE_DIR=tmp, UNSUPPORTED_STOP=f"{tmp}/stop",
                            unsupported_reference_path=f"{tmp}/removed.json",
                            unsupported_runner_pid=str(runner.pid),
                            unsupported_runner_launcher_pid=str(runner.pid))
                    finally:
                        runner.kill()
                        runner.wait()
                    self.assertEqual(result.returncode, status, result.stderr)
                    if status:
                        self.assertIn("still runs 60s after", result.stderr)


class ExpandedConfigTest(unittest.TestCase):
    """nfpm-package-set.py's configs build in every format from the runners' staging."""

    @classmethod
    def setUpClass(cls) -> None:
        require_tools("nfpm", "bsdtar", "dpkg-deb", "rpm")
        cls.work = Path(tempfile.mkdtemp(prefix="native-upgrade-harness-"))
        staging = cls.work / "staging"
        (staging / "bin").mkdir(parents=True)
        (staging / "lib").mkdir()
        # The binaries the runners stage from the portable Nix outputs.
        for name in ("ah", "ah-fs-snapshots-daemon", "agentharborfs-fuse", "llm-api-proxy"):
            (staging / "bin" / name).write_text(f"staged {name}\n")
        cls.staging = staging

    @classmethod
    def tearDownClass(cls) -> None:
        subprocess.run(["rm", "-rf", "--", str(cls.work)], check=False)

    def expand(self, package: str, packager: str) -> Path:
        output = self.work / f"{package}-{packager}.yaml"
        arch = {"deb": "amd64", "rpm": "x86_64", "archlinux": "x86_64", "apk": "x86_64"}[packager]
        result = subprocess.run([sys.executable, str(HARNESS_DIR / "nfpm-package-set.py"), *SETUP[:1], package,
                                 SETUP[1], arch, str(self.staging), str(output)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return output

    def test_the_staged_binaries_are_kept(self) -> None:
        self.expand("agent-harbor", "deb")
        self.assertEqual((self.staging / "bin/ah").read_text(), "staged ah\n")

    def test_each_config_builds_with_only_its_own_and_the_base_image_dependencies(self) -> None:
        allowed = re.compile(r"^(!|agent-harbor|tmux$|fuse3$)")
        for packager in PACKAGERS:
            for package in PACKAGE_SET:
                with self.subTest(packager=packager, package=package):
                    built = build(self.expand(package, packager).read_text(), packager,
                                  self.work / f"out-{package}-{packager}")
                    depends, recommends = relations(built, packager)
                    self.assertEqual(recommends, [])
                    self.assertEqual([name for name in depends if not allowed.match(name)], [])
                    if package == "agent-harbor":
                        for component in PACKAGE_SET[:2]:
                            self.assertTrue(any(name.startswith(component) and "0.0.100" in name
                                                for name in depends), depends)


def relations(package: Path, packager: str) -> tuple[list[str], list[str]]:
    """The dependency and recommendation names, with their versions, as the package manager reads them."""
    if packager == "deb":
        fields = {key: run("dpkg-deb", "-f", str(package), key).strip() for key in ("Depends", "Recommends")}
        depends = [re.sub(r"\s+", "", item) for item in fields["Depends"].split(",") if item.strip()]
        return depends, [item for item in fields["Recommends"].split(",") if item.strip()]
    if packager == "rpm":
        depends = [line.replace(" ", "") for line in run("rpm", "-qp", "--requires", str(package)).splitlines()
                   if line and not line.startswith(("rpmlib(", "/bin/sh"))]
        return depends, run("rpm", "-qp", "--recommends", str(package)).split()
    info = pkginfo(package)
    return [value for key, value in info if key == "depend"], [value for key, value in info if key == "optdepend"]


# A stand-in Incus client: its instances and bridges are files under
# $FAKE_INCUS. Its host also has a machine and a bridge the harness does not
# own, and `incus info` prints server settings; none of that may be recorded.
FAKE_INCUS = r"""#!/usr/bin/env bash
set -eu
[ "${1:-}" != --project ] || shift 2
# $FAKE_TAKEN, a pattern: the first name asked for that matches it exists already.
kind=instance; [ "$1" != network ] || kind=network
for name in "$@"; do
  # shellcheck disable=SC2254 # a pattern on purpose
  case "$kind/$name" in ${FAKE_TAKEN:-none})
    [ -e "$FAKE_INCUS/taken" ] || { echo "$name" >"$FAKE_INCUS/taken"; touch "$FAKE_INCUS/$kind/$name"; } ;;
  esac
done
have() { [ -e "$FAKE_INCUS/$1/$2" ] || { echo "Error: $2 not found" >&2; exit 1; }; }
case "$1 ${2:-}" in
"version ") echo "Server version: 6.0" ;;
"info ") echo "config: OTHER-MACHINE server settings" ;;
"project list") echo '[{"name":"default","description":"OTHER-MACHINE"}]' ;;
"project get-current") echo default ;;
"network create") touch "$FAKE_INCUS/network/$3"; [ "${FAKE_HALF:-}" != network ] || exit 1 ;;
"network list") echo '[{"name":"OTHER-MACHINE-bridge"}]' ;;
"network get") have network "$3"; echo 10.9.8.1/24 ;;
"network show") have network "$3"; echo "name: $3" ;;
"network delete") have network "$3"; rm "$FAKE_INCUS/network/$3" ;;
"config show" | "snapshot "*) have instance "$3" ;;
"list "*) python3 -c '
import json, os, sys
names = os.listdir(sys.argv[1]) + ["OTHER-MACHINE"]
wanted = [a for a in sys.argv[2:] if not a.startswith("--")]
print(json.dumps([{"name": n} for n in names if not wanted or any(n.startswith(w) for w in wanted)]))' \
  "$FAKE_INCUS/instance" "${@:2}" ;;
"init "*) touch "$FAKE_INCUS/instance/$3"; [ "${FAKE_HALF:-}" != instance ] || exit 1 ;;
"start "*) have instance "$2"; echo "Error: the instance failed to start" >&2; exit 1 ;;
"delete "*) have instance "$2"; rm "$FAKE_INCUS/instance/$2" ;;
"info "*) have instance "$2" ;;
*) echo "fake incus: unexpected: $*" >&2; exit 9 ;;
esac
"""


class FailedIncusPreparationTest(unittest.TestCase):
    """A preparation that fails removes what it created, also under --keep.

    Every run-incus-* script calls its prepare-incus-*-package-base.sh with
    --keep and exits with its status when it fails, before it learns the names
    of the base and the bridge, so nobody else can remove them. The evidence
    describes only the harness's own machines: on a shared host an unfiltered
    listing is other people's configuration.

    Mock justification: an Incus server is not available in CI, and a real one
    cannot be told to fail at a chosen step. The scripts under test are the
    real ones, in a copy of their directory so that their evidence lands in a
    temporary tree. The host package tools only have to exist, and `curl`
    fails: the DEB preparation, which downloads nothing, fails when its base
    starts, and the other three fail downloading, with their bridge created.
    """

    def run_prepare(self, fmt: str, *args: str, taken: str = "", half: str = "") -> tuple[subprocess.CompletedProcess[str], Path, Path]:
        work = Path(tempfile.mkdtemp(prefix=f"incus-{fmt}-"))
        self.addCleanup(shutil.rmtree, work, ignore_errors=True)
        scripts = work / "tests/native-linux-package-upgrade"
        shutil.copytree(HARNESS_DIR, scripts)
        state, tools = work / "incus", work / "tools"
        for directory in (state / "instance", state / "network", tools):
            directory.mkdir(parents=True)
        for name, body in {"incus": FAKE_INCUS, "curl": "#!/bin/sh\nexit 22\n",
                           **dict.fromkeys(("apk", "createrepo_c", "openssl", "pacman", "repo-add", "rpm"),
                                           "#!/bin/sh\nexit 0\n")}.items():
            (tools / name).write_text(body)
            (tools / name).chmod(0o755)
        env = {k: v for k, v in os.environ.items() if not k.startswith(("AH_INCUS_", "INCUS_"))}
        env.update(PATH=f"{tools}:{env['PATH']}", FAKE_INCUS=str(state), FAKE_TAKEN=taken, FAKE_HALF=half)
        result = subprocess.run([str(scripts / f"prepare-incus-{fmt}-package-base.sh"), *args],
                                capture_output=True, text=True, env=env, timeout=60)
        return result, state, work / "target/test-logs"

    def test_a_failed_preparation_leaves_nothing_behind(self) -> None:
        for fmt in PACKAGERS_INCUS:
            for args in ((), ("--keep",)):
                with self.subTest(fmt=fmt, args=args):
                    result, state, evidence = self.run_prepare(fmt, *args)
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    # Vacuity guard: the bridge was created and then looked at.
                    created = list(evidence.rglob("network-show-after-create.stdout.log"))
                    self.assertTrue(created and created[0].read_text().startswith("name: "), result.stderr)
                    self.assertEqual([p.name for p in state.rglob("*") if p.is_file()], [])

    def test_a_half_finished_creation_is_removed(self) -> None:
        # The client reports a failure after the server made the resource. Only
        # the DEB preparation gets as far as its base here.
        for fmt, half in [*((fmt, "network") for fmt in PACKAGERS_INCUS), ("deb", "instance")]:
            with self.subTest(fmt=fmt, half=half):
                result, state, evidence = self.run_prepare(fmt, "--keep", half=half)
                self.assertNotEqual(result.returncode, 0)
                failed = "network-create" if half == "network" else "base-init"
                self.assertTrue(list(evidence.rglob(f"{failed}.stdout.log")), result.stderr)
                self.assertEqual([p.name for p in state.rglob("*") if p.is_file()], [])

    def test_what_existed_before_is_never_removed(self) -> None:
        # Another run, or its owner, holds the name: the preparation refuses it
        # and must leave it alone.
        for fmt in PACKAGERS_INCUS:
            for taken in ("instance/ah-incus-*-base-*", "instance/ah-incus-*-clone-*", "network/ah*"):
                for args in ((), ("--keep",)):
                    with self.subTest(fmt=fmt, taken=taken, args=args):
                        result, state, _ = self.run_prepare(fmt, *args, taken=taken)
                        self.assertIn("refusing to reuse existing", result.stdout + result.stderr)
                        self.assertNotEqual(result.returncode, 0)
                        name = (state / "taken").read_text().strip()
                        left = [p.name for p in state.rglob("*") if p.is_file() and p.name != "taken"]
                        self.assertEqual(left, [name])

    def test_a_runner_removes_only_the_clone_it_created(self) -> None:
        # The runners need portable binaries before they reach their clone, so
        # their cleanup runs here by itself.
        runners = sorted(HARNESS_DIR.glob("run-incus-*.sh"))
        self.assertEqual(len(runners), 8)
        for runner in runners:
            text = runner.read_text()
            with self.subTest(runner=runner.name):
                self.assertRegex(text, r'(?m)^CREATED_CLONE=0$')
                self.assertRegex(text, r'\n  CREATED_CLONE=1\n  run_incus_capture "\$INCUS_DIR" "clone-copy-from-snapshot" copy ')
            for created in ("0", "1"):
                with self.subTest(runner=runner.name, created=created):
                    result = call_function(
                        runner, ["capture_failure_evidence", "cleanup_on_exit"],
                        "capture_failure_evidence; cleanup_on_exit",
                        prelude='mkdir() { :; }\nincus_cmd() { echo "incus $*" >&2; }\ninstance_exists() { :; }\n'
                                'pull_guest_evidence() { :; }\n'
                                'delete_instance_with_evidence() { echo "DELETED $1"; }',
                        CREATED_CLONE=created, INCUS_PROJECT="p", CLONE_INSTANCE="the-clone", INCUS_DIR="/nonexistent",
                        PREPARED_BASE_CREATED="0", BASE_INSTANCE="", NETWORK_NAME="", BASE_ARTIFACT_ID="")
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.split(), ["DELETED", "the-clone"] if created == "1" else [])

    def test_the_evidence_names_no_other_machine(self) -> None:
        for fmt in PACKAGERS_INCUS:
            with self.subTest(fmt=fmt):
                _, _, evidence = self.run_prepare(fmt)
                files = [p for p in evidence.rglob("*") if p.is_file()]
                self.assertTrue(files)
                self.assertEqual([p.name for p in files if "OTHER-MACHINE" in p.read_text(errors="replace")], [])

    def test_no_incus_script_records_a_host_wide_listing(self) -> None:
        # The workload scripts need portable binaries, so their calls are read.
        listing = re.compile(r"\bincus(?:_cmd)? (?:(?:network |project )?list --format|info(?! >/dev/null| \"\$))")
        scripts = sorted(HARNESS_DIR.glob("*incus*.sh"))
        self.assertEqual(len(scripts), 12)
        for script in scripts:
            with self.subTest(script=script.name):
                calls = [line.strip() for line in script.read_text().splitlines()
                         if not line.lstrip().startswith("#") and listing.search(line)]
                self.assertEqual(calls, [])


class IncusPrerequisitesTest(unittest.TestCase):
    """The steps of a base preparation that failed on real hosts, one by one.

    Mock justification: for the stop, an Incus server cannot be told to finish
    a shutdown between two calls, so its answers are given here. The index is
    signed and checked with the real openssl and apk.
    """

    def test_a_guest_that_stopped_by_itself_is_no_failure(self) -> None:
        # The clean stop timed out, and so the forced stop is tried.
        for fmt in PACKAGERS_INCUS:
            script = HARNESS_DIR / f"prepare-incus-{fmt}-package-base.sh"
            for status, accepted in (("Stopped", True), ("Running", False), (None, False)):
                with self.subTest(fmt=fmt, status=status):
                    machines = [{"name": "base-10", "status": "Stopped"}]
                    if status:
                        machines.append({"name": "base-1", "status": status})
                    result = call_function(
                        script, ["instance_is_stopped", "stop_instance"], "stop_instance base-1 /unused key",
                        prelude='run_incus_capture() { return 1; }\nincus_cmd() { printf "%s" "$MACHINES"; }',
                        MACHINES=json.dumps(machines))
                    self.assertEqual(result.returncode == 0, accepted, result.stderr)

    def test_the_apk_index_is_trusted_only_with_its_key_and_unchanged(self) -> None:
        require_tools("apk", "openssl")
        with tempfile.TemporaryDirectory(prefix="apk-index-") as tmp:
            work, key = Path(tmp), "test.rsa.pub"

            def index(name: str) -> bytes:
                record = (f"C:Q1AAAAAAAAAAAAAAAAAAAAAAAAAAA=\nP:{name}\nV:1-r0\nA:x86_64\nS:1\nI:1\nT:t\n"
                          "U:u\nL:MIT\n\n").encode()
                buffer = io.BytesIO()
                with tarfile.open(fileobj=buffer, mode="w:gz") as tar:
                    info = tarfile.TarInfo("APKINDEX")
                    info.size = len(record)
                    tar.addfile(info, io.BytesIO(record))
                return buffer.getvalue()

            def selects_probe(repository: Path, trusted: bool) -> subprocess.CompletedProcess[str]:
                root = Path(tempfile.mkdtemp(dir=work))
                (root / "etc/apk/keys").mkdir(parents=True)
                (root / "etc/apk/arch").write_text("x86_64\n")
                (root / "etc/apk/repositories").write_text(f"{repository}\n")
                if trusted:
                    shutil.copy(work / "signed" / key, root / "etc/apk/keys")
                apk = ["apk", "--root", str(root), "--arch", "x86_64", "--usermode", "--no-cache"]
                subprocess.run([*apk, "--initdb", "add"], capture_output=True, check=False, timeout=60)
                return subprocess.run([*apk, "add", "--simulate", "probe"], capture_output=True, text=True, timeout=60)

            path = work / "signed/x86_64/APKINDEX.tar.gz"
            path.parent.mkdir(parents=True)
            path.write_bytes(index("probe"))
            signed = call_function(HARNESS_DIR / "prepare-incus-apk-package-base.sh", ["sign_prereq_index"],
                                   f"sign_prereq_index '{path}'", PREREQ_REPO_DIR=str(work / "signed"),
                                   PREREQ_KEY_NAME=key)
            self.assertEqual(signed.returncode, 0, signed.stderr)
            self.assertEqual(sorted(p.name for p in (work / "signed").iterdir()), [key, "x86_64"])

            accepted = selects_probe(work / "signed", trusted=True)
            self.assertEqual(accepted.returncode, 0, accepted.stderr)
            self.assertNotEqual(selects_probe(work / "signed", trusted=False).returncode, 0)

            # The same signature over another index.
            segment = zlib.decompressobj(31)
            segment.decompress(path.read_bytes())
            signature = path.read_bytes()[:-len(segment.unused_data)]
            changed = work / "changed/x86_64/APKINDEX.tar.gz"
            changed.parent.mkdir(parents=True)
            changed.write_bytes(signature + index("other") + index("probe"))
            self.assertNotEqual(selects_probe(work / "changed", trusted=True).returncode, 0)

    def test_a_failed_signing_leaves_no_private_key(self) -> None:
        with tempfile.TemporaryDirectory(prefix="apk-key-") as tmp:
            work = Path(tmp)
            for name in ("tools", "tmp", "repo"):
                (work / name).mkdir()
            # It writes the key and fails at the signature.
            (work / "tools/openssl").write_text(
                '#!/bin/sh\n[ "$1" != dgst ] || { ls "$TMPDIR"/*/key.pem >"$SEEN"; exit 7; }\n'
                'while [ $# -gt 0 ]; do [ "$1" != -out ] || echo key >"$2"; shift; done\n')
            (work / "tools/openssl").chmod(0o755)
            result = call_function(HARNESS_DIR / "prepare-incus-apk-package-base.sh", ["sign_prereq_index"],
                                   "sign_prereq_index /unused; echo CONTINUED", TMPDIR=str(work / "tmp"),
                                   PATH=f"{work / 'tools'}:{os.environ['PATH']}", SEEN=str(work / "seen"),
                                   PREREQ_REPO_DIR=str(work / "repo"), PREREQ_KEY_NAME="test.rsa.pub")
            self.assertEqual(result.returncode, 7, result.stderr)
            self.assertEqual(result.stdout, "")
            self.assertTrue((work / "seen").read_text().strip())  # Vacuity guard: there was a key.
            self.assertEqual(list((work / "tmp").iterdir()), [])

    def test_the_pacman_prerequisites_include_what_they_depend_on(self) -> None:
        script = HARNESS_DIR / "prepare-incus-pacman-package-base.sh"
        database = {"core": {"libb": "%PROVIDES%\nlibb.so=1-64\n"},
                    "extra": {"tool": "%DEPENDS%\nliba>=2\nlibb.so=1-64\n", "liba": "%DEPENDS%\ntool\n",
                              "unused": "", "broken": "%DEPENDS%\nnowhere.so=1-64\n"}}
        with tempfile.TemporaryDirectory(prefix="pacman-db-") as tmp:
            for repo, packages in database.items():
                for name, more in packages.items():
                    entry = Path(tmp) / f"{repo}-extracted" / f"{name}-1-1"
                    entry.mkdir(parents=True)
                    (entry / "desc").write_text(f"%FILENAME%\n{name}-1-1.pkg.tar.zst\n\n%NAME%\n{name}\n\n{more}")
            result = call_function(script, ["resolve_prereq_closure"], "resolve_prereq_closure tool", PREREQ_DB_DIR=tmp)
            self.assertEqual(sorted(result.stdout.splitlines()),
                             ["core libb libb-1-1.pkg.tar.zst", "extra liba liba-1-1.pkg.tar.zst",
                              "extra tool tool-1-1.pkg.tar.zst"], result.stderr)
            broken = call_function(script, ["resolve_prereq_closure"], "resolve_prereq_closure broken", PREREQ_DB_DIR=tmp)
            self.assertNotEqual(broken.returncode, 0)
            self.assertIn("nowhere.so", broken.stderr)


if __name__ == "__main__":
    unittest.main()
