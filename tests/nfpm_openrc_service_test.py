#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Alpine package runs the snapshot daemon under OpenRC (IS-M6).

Alpine's init system is OpenRC, which does not read the systemd units the
other native packages ship. The operator decided on 2026-11-20 (Q3/Q11 of the
install-script draft) that the .apk ships an OpenRC service for
ah-fs-snapshots-daemon and that the completion step matches the init system
(milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org, IS-M6).

These cases build real packages with nfpm from the real packaging/nfpm/*.yaml
configs, expanded the way scripts/build-lightweight-packages.sh expands them
(the helpers are tests/nfpm_oq_conflict_test.py's), and read each archive
back:

- the agent-harbor .apk carries
  /etc/init.d/ah-fs-snapshots-daemon, mode 0755, starting with the
  openrc-run shebang and byte-equal to packaging/openrc/ah-fs-snapshots-daemon;
- their .deb, .rpm and Arch packages do not, and still carry the systemd
  socket (the vacuity guard: the reader does see service files);
- agent-harbor-fs, which carries no snapshot daemon, gets no init script.

The init script itself must parse under `sh -n` and must give the daemon the
rendezvous the systemd socket unit gives it: the same socket path, a
directory of the socket unit's DirectoryMode owned by root and the
SocketGroup. The values are read from packaging/systemd/, so the two cannot
drift apart unnoticed. The package's postinstall, run against a stand-in
init-script path, must print the OpenRC steps install/install.sh prints on
Alpine, and only the systemd step when the systemd units are what is
installed. Every script that expands the nFPM configs must expand
${OPENRC_DIR}, or its package builds would fail on the unexpanded source.

The OpenRC hot upgrade (idle re-exec, specs/Daemon-Hot-Upgrades.md "Under
OpenRC: idle re-exec"): the service passes `--replace-via ${command}` and no
--idle-exit-after, and offers `rc-service ah-fs-snapshots-daemon upgrade`,
which sends SIGHUP through supervise-daemon only to a daemon started with
--replace-via and otherwise names the restart. The postinstall runs that
command after the payload is activated, and only when the service is
started; the systemd branch never calls rc-service.

The replacement deadline (specs/Daemon-Hot-Upgrades.md "Under OpenRC: idle
re-exec", "Deadline"; IS-M6 Q3, approved 2026-11-25): upgrade() waits up to
5 seconds after the signal and reports the outcome from the daemon's PID file
(a new inode means a new image started) and its replacement-status.json:
"replaced, now <version>" and "deferred by live work (...)" exit 0; an
overdue or failed replacement, and a daemon started without --replace-via,
exit 1 and name `rc-service ah-fs-snapshots-daemon restart`. The
postinstall prints that outcome and still exits 0.

With AH_OPENRC_CONTAINER_TEST=1 and docker reachable, the init script is
also loaded by the real openrc-run in an alpine container this test creates
and removes by its ID: `describe` and the dependency resolution must work,
and a start with a stand-in daemon must create the socket directory with the
socket unit's mode and group.

Mock justification: the payload binaries are the stand-ins of
tests/nfpm_oq_conflict_test.py; the property under test is which files each
packager puts in the archive, not what the payloads do. The postinstall runs
with its existing test seams (AH_PACKAGE_SOURCE_ROOT pointing at a missing
directory, so activation is skipped, and the AH_NFPM_* service-file paths)
because a real run would modify the host's /etc and /var/lib; the hot-upgrade
cases add a fake rc-service and a fake `ah` that record their calls in one
log, so the order of activation and upgrade is observable, and run upgrade()
with stand-ins for openrc-run's ebegin/eend/ewarn and supervise-daemon,
against real processes whose command lines do or do not carry --replace-via.
The container
case's stand-in daemon is a shell loop: the real daemon needs root ZFS/Btrfs
access, and what is checked there is OpenRC's handling of the script.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from nfpm_oq_conflict_test import ROOT, build, expand, run, stage  # noqa: E402

DAEMON_CONFIGS = ("agent-harbor",)
OTHER_PACKAGERS = ("archlinux", "deb", "rpm")
INIT_SCRIPT = ROOT / "packaging/openrc/ah-fs-snapshots-daemon"
INIT_DST = "etc/init.d/ah-fs-snapshots-daemon"
SOCKET_DST = "usr/lib/systemd/system/ah-fs-snapshots-daemon.socket"
SHEBANG = "#!/sbin/openrc-run"
POSTINSTALL = ROOT / "packaging/nfpm/scripts/postinstall.sh"
# The OpenRC commands install/install.sh prints on Alpine; the postinstall
# names a placeholder user where install.sh names "$USER".
OPENRC_STEPS = (
    "sudo addgroup <user> agent-harbor",
    "sudo rc-update add ah-fs-snapshots-daemon default",
    "sudo rc-service ah-fs-snapshots-daemon start",
)
SYSTEMD_STEP = "sudo systemctl enable --now ah-fs-snapshots-daemon.socket"


def unit_value(unit: Path, key: str) -> str:
    """The value of `key=` in a systemd unit file (the last assignment wins)."""
    values = [line.split("=", 1)[1].strip() for line in unit.read_text().splitlines()
              if line.startswith(f"{key}=")]
    if not values:
        raise AssertionError(f"{unit} sets no {key}=")
    return values[-1]


def listing(packager: str, package: Path) -> dict[str, str]:
    """Each file path in the package (no leading ./ or /) mapped to its mode string."""
    if packager == "deb":
        lines = run("dpkg-deb", "-c", str(package)).splitlines()
        return {line.split()[-1].lstrip("./"): line.split()[0] for line in lines}
    if packager == "rpm":
        lines = run("rpm", "-qp", "--qf", "[%{FILEMODES:perms} %{FILENAMES}\n]", str(package)).splitlines()
        return {line.split()[1].lstrip("/"): line.split()[0] for line in lines if line.strip()}
    lines = run("bsdtar", "-tvf", str(package)).splitlines()
    return {line.split()[-1].lstrip("./"): line.split()[0] for line in lines}


class OpenRcServicePackagingTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        for tool in ("nfpm", "bsdtar", "dpkg-deb", "rpm"):
            if not shutil.which(tool):
                raise AssertionError(f"{tool} is not on PATH: run inside the dev shell")
        cls.work = Path(tempfile.mkdtemp(prefix="nfpm-openrc-service-"))
        cls.variables = stage(cls.work / "stage")

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.work, ignore_errors=True)

    def package(self, name: str, packager: str) -> Path:
        text = expand((ROOT / f"packaging/nfpm/{name}.yaml").read_text(), self.variables)
        return build(text, packager, self.work / name / packager)

    def test_only_the_apk_of_the_daemon_packages_carries_the_init_script(self) -> None:
        self.assertTrue(INIT_SCRIPT.is_file(), f"{INIT_SCRIPT} does not exist")
        for name in DAEMON_CONFIGS:
            with self.subTest(config=name, packager="apk"):
                apk = self.package(name, "apk")
                files = listing("apk", apk)
                self.assertEqual(files.get(INIT_DST), "-rwxr-xr-x", f"{INIT_DST} in {sorted(files)}")
                body = run("bsdtar", "-xOf", str(apk), INIT_DST)
                self.assertEqual(body.splitlines()[0], SHEBANG)
                self.assertEqual(body, INIT_SCRIPT.read_text())
            for packager in OTHER_PACKAGERS:
                with self.subTest(config=name, packager=packager):
                    files = listing(packager, self.package(name, packager))
                    self.assertIn(SOCKET_DST, files, "vacuity guard: the reader sees the systemd socket")
                    self.assertNotIn(INIT_DST, files)

    def test_the_package_without_the_daemon_carries_no_init_script(self) -> None:
        files = listing("apk", self.package("agent-harbor-fs", "apk"))
        self.assertIn("usr/bin/agentharborfs-fuse", files, "vacuity guard: the listing is read")
        self.assertNotIn(INIT_DST, files)

    def test_the_init_script_parses_and_matches_the_systemd_rendezvous(self) -> None:
        subprocess.run(["sh", "-n", str(INIT_SCRIPT)], check=True)
        text = INIT_SCRIPT.read_text()
        self.assertEqual(text.splitlines()[0], SHEBANG)
        self.assertTrue(os.access(INIT_SCRIPT, os.X_OK), "the repository copy is executable")
        socket_unit = ROOT / "packaging/systemd/ah-fs-snapshots-daemon.socket"
        service_unit = ROOT / "packaging/systemd/ah-fs-snapshots-daemon.service"
        socket_path = unit_value(socket_unit, "ListenStream")
        self.assertIn(f"--socket-path {socket_path}", unit_value(service_unit, "ExecStart"))
        socket_dir = str(Path(socket_path).parent)
        self.assertIn(f'socket_dir="{socket_dir}"', text)
        self.assertIn("--socket-path ${socket_dir}/" + Path(socket_path).name + " ", text)
        self.assertIn('command="/usr/bin/ah-fs-snapshots-daemon"', text)
        self.assertIn('supervisor="supervise-daemon"', text)
        mode = unit_value(socket_unit, "DirectoryMode")
        owner = f"{unit_value(socket_unit, 'SocketUser')}:{unit_value(socket_unit, 'SocketGroup')}"
        self.assertRegex(text, rf'checkpath --directory --mode {mode} --owner {owner} "\$\{{socket_dir\}}"')
        depend = re.search(r"^depend\(\) \{\n(.*?)^\}", text, re.S | re.M)
        self.assertIsNotNone(depend, "the script defines depend()")
        self.assertIn("need localmount", depend.group(1))

    def test_the_init_script_offers_the_idle_reexec_upgrade(self) -> None:
        text = INIT_SCRIPT.read_text()
        command_args = re.search(r'^command_args="([^"]*)"', text, re.M)
        self.assertIsNotNone(command_args, "the script sets command_args")
        self.assertIn("--replace-via ${command}", command_args.group(1))
        self.assertNotIn("--idle-exit-after", command_args.group(1))
        self.assertRegex(text, r'(?m)^extra_started_commands="upgrade"$')
        upgrade = re.search(r"^upgrade\(\) \{\n(.*?)^\}", text, re.S | re.M)
        self.assertIsNotNone(upgrade, "the script defines upgrade()")
        self.assertIn('supervise-daemon "${RC_SVCNAME}" --signal HUP', upgrade.group(1))

    def run_upgrade(self, daemon_argv: list[str] | None, on_signal: str = "",
                    status: str | None = None) -> tuple[int, str, list[str]]:
        """Run the init script's upgrade() against a real process.

        `daemon_argv` is the stand-in daemon's command line, whose PID goes in
        the PID file the daemon writes beside its socket; None leaves no PID
        file, as when the daemon is not running. `status` is the
        replacement-status.json the daemon has kept before the request, and
        `on_signal` is shell run in place of the daemon's reaction to the
        signal (with $socket_dir set): what the daemon writes there decides
        what upgrade() reports. The report wait is cut to 1 s here; its
        default is checked on its own.
        """
        work = Path(tempfile.mkdtemp(dir=self.work, prefix="upgrade-"))
        calls = work / "calls.log"
        calls.write_text("")
        if status is not None:
            (work / "replacement-status.json").write_text(status)
        version = work / "launcher"
        version.write_text("#!/bin/sh\necho 'ah-fs-snapshots-daemon 9.9.9'\n")
        version.chmod(0o755)
        daemon = None
        if daemon_argv is not None:
            daemon = subprocess.Popen(daemon_argv)
            (work / "ah-fs-snapshots-daemon.pid").write_text(f"{daemon.pid}\n")
        harness = f"""
ebegin() {{ printf 'ebegin %s\\n' "$*"; }}
eend() {{ printf 'eend %s\\n' "$1"; return "$1"; }}
einfo() {{ printf 'einfo %s\\n' "$*"; }}
ewarn() {{ printf 'ewarn %s\\n' "$*"; }}
eerror() {{ printf 'eerror %s\\n' "$*"; }}
supervise-daemon() {{ printf 'supervise-daemon %s\\n' "$*" >> '{calls}'; {on_signal}
}}
RC_SVCNAME=ah-fs-snapshots-daemon
. '{INIT_SCRIPT}'
socket_dir='{work}'
command='{version}'
replacement_report_wait=1
upgrade
"""
        try:
            result = subprocess.run(["sh", "-c", harness], capture_output=True, text=True)
        finally:
            if daemon is not None:
                daemon.kill()
                daemon.wait()
        return result.returncode, result.stdout + result.stderr, calls.read_text().splitlines()

    def test_upgrade_signals_only_a_daemon_started_with_replace_via(self) -> None:
        sleeper = [sys.executable, "-c", "import time; time.sleep(30)"]
        status, out, calls = self.run_upgrade([*sleeper, "--socket-path", "/x",
                                               "--replace-via", "/usr/bin/ah-fs-snapshots-daemon"])
        self.assertEqual(status, 0, out)
        self.assertEqual(calls, ["supervise-daemon ah-fs-snapshots-daemon --signal HUP"], out)

        status, out, calls = self.run_upgrade([*sleeper, "--socket-path", "/x"])
        self.assertEqual(calls, [], "a daemon without --replace-via got the signal")
        self.assertIn("rc-service ah-fs-snapshots-daemon restart", out)
        self.assertEqual(status, 1, f"a daemon that cannot be replaced exits 0: {out}")

        status, out, calls = self.run_upgrade(None)
        self.assertEqual(calls, [], "signalled with no daemon running")
        self.assertEqual(status, 0, out)

    SLEEPER_WITH_FLAG = [sys.executable, "-c", "import time; time.sleep(30)", "--socket-path", "/x",
                         "--replace-via", "/usr/bin/ah-fs-snapshots-daemon"]

    @staticmethod
    def status_json(state: str, live_work: str = "client connection (1)", deadline: int = 86400) -> str:
        """A replacement-status.json as the daemon writes it (compact JSON)."""
        return ('{"state":"%s","version":"0.7.0","activated_version":"ah-fs-snapshots-daemon 9.9.9",'
                '"requested_at_unix":1,"updated_at_unix":2,"waited_secs":90000,"deadline_secs":%d,'
                '"live_work":[{"kind":"client connection","count":1}],"live_work_text":"%s"}\n'
                % (state, deadline, live_work))

    def test_upgrade_reports_replaced_when_a_new_image_rewrote_the_pid_file(self) -> None:
        # The new image writes its PID file under a new inode (rename).
        replaced = ('pid=$(cat "$socket_dir/ah-fs-snapshots-daemon.pid"); '
                    'printf "%s\\n" "$pid" > "$socket_dir/pid.new"; '
                    'mv "$socket_dir/pid.new" "$socket_dir/ah-fs-snapshots-daemon.pid"')
        status, out, calls = self.run_upgrade(self.SLEEPER_WITH_FLAG, on_signal=replaced,
                                              status=self.status_json("failed"))
        self.assertEqual(calls, ["supervise-daemon ah-fs-snapshots-daemon --signal HUP"], out)
        self.assertEqual(status, 0, out)
        self.assertIn("replaced, now ah-fs-snapshots-daemon 9.9.9", out)

    def test_upgrade_reports_a_deferral_with_its_live_work_and_exits_0(self) -> None:
        deferred = f"printf '%s' '{self.status_json('pending')}' > \"$socket_dir/replacement-status.json\""
        status, out, _ = self.run_upgrade(self.SLEEPER_WITH_FLAG, on_signal=deferred)
        self.assertEqual(status, 0, out)
        self.assertIn("deferred by live work (client connection (1))", out)
        self.assertIn("replaced when it ends", out)
        self.assertIn("reported as overdue after 24 h", out)

    def test_upgrade_exits_1_for_an_overdue_or_failed_replacement(self) -> None:
        status, out, calls = self.run_upgrade(self.SLEEPER_WITH_FLAG, status=self.status_json("overdue"))
        self.assertEqual(calls, ["supervise-daemon ah-fs-snapshots-daemon --signal HUP"], out)
        self.assertEqual(status, 1, out)
        self.assertIn("overdue", out)
        self.assertIn("client connection (1)", out)
        self.assertIn("rc-service ah-fs-snapshots-daemon restart", out)

        status, out, _ = self.run_upgrade(self.SLEEPER_WITH_FLAG, status=self.status_json("failed", ""))
        self.assertEqual(status, 1, out)
        self.assertIn("failed", out)
        self.assertIn("rc-service ah-fs-snapshots-daemon restart", out)

    def test_upgrade_waits_up_to_5_seconds_by_default(self) -> None:
        self.assertRegex(INIT_SCRIPT.read_text(), r'(?m)^replacement_report_wait="\$\{replacement_report_wait:-5\}"$|^replacement_report_wait=5$')

    def run_hooked_postinstall(self, rc_status: int, systemd: bool = False,
                               upgrade_status: int = 0) -> list[str]:
        """Run the postinstall with activation reaching a fake `ah`, and a fake
        rc-service, both recording into one log, so their order shows. The
        fake `upgrade` prints an outcome line and exits `upgrade_status`; the
        postinstall must print it and still succeed."""
        work = Path(tempfile.mkdtemp(dir=self.work, prefix="hooked-"))
        calls = work / "calls.log"
        calls.write_text("")
        fake_bin = work / "bin"
        fake_bin.mkdir()
        rc_service = fake_bin / "rc-service"
        rc_service.write_text(
            '#!/bin/sh\nprintf "rc-service %s\\n" "$*" >> "$CALLS"\n'
            'case "$*" in *status*) exit "$RC_STATUS";; esac\n'
            'case "$*" in *upgrade*) echo "upgrade outcome: $RC_UPGRADE_OUTCOME"; exit "$RC_UPGRADE_STATUS";; esac\n'
            'exit 0\n')
        rc_service.chmod(0o755)
        fake_ah = fake_bin / "ah"
        fake_ah.write_text('#!/bin/sh\nprintf "ah %s\\n" "$1 $2" >> "$CALLS"\n')
        fake_ah.chmod(0o755)
        payload = work / "payload" / "9.9.9"
        (payload / "bin").mkdir(parents=True)
        openrc_service = work / "init.d" / "ah-fs-snapshots-daemon"
        openrc_service.parent.mkdir()
        shutil.copy(INIT_SCRIPT, openrc_service)
        systemd_runtime = work / "run-systemd"
        if systemd:
            systemd_runtime.mkdir()
        environment = {
            "PATH": f"{fake_bin}:{os.environ['PATH']}",
            "CALLS": str(calls),
            "RC_STATUS": str(rc_status),
            "RC_UPGRADE_STATUS": str(upgrade_status),
            "RC_UPGRADE_OUTCOME": "overdue" if upgrade_status else "replaced",
            "AH_NFPM_INSTALLED_VERSION_DIR": str(payload),
            "AH_NFPM_AH_BIN": str(fake_ah),
            "AH_ACTIVATION_STORE": str(work / "store"),
            "AH_NFPM_SYSTEMD_RUNTIME_DIR": str(systemd_runtime),
            "AH_NFPM_SYSTEMD_SERVICE_FILE": str(ROOT / "packaging/systemd/ah-fs-snapshots-daemon.service"),
            "AH_NFPM_OPENRC_SERVICE_FILE": str(work / "absent" if systemd else openrc_service),
        }
        result = subprocess.run(["sh", str(POSTINSTALL)], env=environment, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        if rc_status == 0 and not systemd:
            self.assertIn(f"upgrade outcome: {environment['RC_UPGRADE_OUTCOME']}", result.stdout,
                          "the postinstall hid the upgrade's outcome")
        return calls.read_text().splitlines()

    def test_postinstall_requests_the_upgrade_after_activation_when_started(self) -> None:
        self.assertEqual(self.run_hooked_postinstall(rc_status=0),
                         ["ah daemon activate-installed-version",
                          "rc-service -q ah-fs-snapshots-daemon status",
                          "rc-service ah-fs-snapshots-daemon upgrade"])
        # Stopped (3) or unknown to OpenRC (1): the next start runs the new binary.
        for stopped in (1, 3):
            self.assertEqual(self.run_hooked_postinstall(rc_status=stopped),
                             ["ah daemon activate-installed-version",
                              "rc-service -q ah-fs-snapshots-daemon status"], stopped)
        # An overdue or failed replacement (upgrade exits 1) never fails the
        # package transaction.
        self.assertEqual(self.run_hooked_postinstall(rc_status=0, upgrade_status=1),
                         ["ah daemon activate-installed-version",
                          "rc-service -q ah-fs-snapshots-daemon status",
                          "rc-service ah-fs-snapshots-daemon upgrade"])
        calls = self.run_hooked_postinstall(rc_status=0, systemd=True)
        self.assertEqual(calls, ["ah daemon activate-installed-version"],
                         "the systemd branch called rc-service")

    def run_postinstall(self, **service_files: Path) -> str:
        environment = {
            "PATH": os.environ["PATH"],
            "AH_PACKAGE_SOURCE_ROOT": str(self.work / "no-package-source"),
            "AH_ACTIVATION_STORE": str(self.work / "store"),
            "AH_NFPM_SYSTEMD_RUNTIME_DIR": str(service_files.get("systemd_runtime", self.work / "absent")),
            "AH_NFPM_SYSTEMD_SERVICE_FILE": str(service_files.get("systemd_service", self.work / "absent")),
            "AH_NFPM_OPENRC_SERVICE_FILE": str(service_files.get("openrc_service", self.work / "absent")),
        }
        result = subprocess.run(["sh", str(POSTINSTALL)], env=environment, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def test_postinstall_prints_the_step_for_the_installed_init_system(self) -> None:
        openrc_service = self.work / "init.d" / "ah-fs-snapshots-daemon"
        openrc_service.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(INIT_SCRIPT, openrc_service)
        out = self.run_postinstall(openrc_service=openrc_service)
        for step in OPENRC_STEPS:
            self.assertIn(step, out)
        self.assertNotIn("systemctl", out)
        self.assertNotIn("gpasswd", out)

        systemd_runtime = self.work / "run-systemd"
        systemd_runtime.mkdir(exist_ok=True)
        out = self.run_postinstall(systemd_runtime=systemd_runtime,
                                   systemd_service=ROOT / "packaging/systemd/ah-fs-snapshots-daemon.service")
        self.assertIn(SYSTEMD_STEP, out, "vacuity guard: the systemd branch still prints")
        self.assertNotIn("rc-update", out)
        self.assertNotIn("rc-service", out)

        out = self.run_postinstall()
        self.assertNotIn("rc-update", out, "no init script installed, no OpenRC step")

    def test_preremove_takes_the_service_down_only_on_final_removal(self) -> None:
        # Fake rc-service and rc-update record their arguments: the real ones
        # would change the host's runlevels.
        fake_bin = self.work / "fake-openrc-bin"
        fake_bin.mkdir(exist_ok=True)
        calls = self.work / "openrc-calls.log"
        for tool in ("rc-service", "rc-update"):
            path = fake_bin / tool
            path.write_text(f'#!/bin/sh\nprintf "{tool} %s\\n" "$*" >> "$OPENRC_CALLS"\n')
            path.chmod(0o755)
        openrc_service = self.work / "preremove-init.d" / "ah-fs-snapshots-daemon"
        openrc_service.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(INIT_SCRIPT, openrc_service)

        def preremove(service_file: Path, *arguments: str) -> list[str]:
            calls.write_text("")
            environment = {
                "PATH": f"{fake_bin}:{os.environ['PATH']}",
                "OPENRC_CALLS": str(calls),
                "AH_NFPM_SYSTEMD_RUNTIME_DIR": str(self.work / "absent"),
                "AH_NFPM_OPENRC_SERVICE_FILE": str(service_file),
                # No uninstalling user: the login-item cleanup touches nothing.
                "AH_UNINSTALL_HOME": str(self.work / "absent-home"),
            }
            result = subprocess.run(["sh", str(ROOT / "packaging/nfpm/scripts/preremove.sh"), *arguments],
                                    env=environment, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            return calls.read_text().splitlines()

        # apk passes the package version to .pre-deinstall.
        self.assertEqual(preremove(openrc_service, "0.6.17-r1"),
                         ["rc-service ah-fs-snapshots-daemon stop",
                          "rc-update --all del ah-fs-snapshots-daemon"])
        for upgrade in ("upgrade", "1"):
            self.assertEqual(preremove(openrc_service, upgrade), [], upgrade)
        self.assertEqual(preremove(self.work / "absent", "0.6.17-r1"), [], "no init script, no OpenRC call")

    def test_every_config_expander_expands_openrc_dir(self) -> None:
        # The configs are expanded in two ways. The release build's
        # scripts/build-lightweight-packages.sh runs a sed list, which must name
        # ${OPENRC_DIR} beside ${SYSTEMD_DIR}. The package-upgrade harnesses
        # expand through tests/native-linux-package-upgrade/nfpm-package-set.py
        # since BPP-M2p replaced their 24 sed copies with it (6ff98d45899): it
        # takes its variables from tests/lib/nfpm_packages.py's stage() and its
        # expand() refuses a name it was not given, so it is run here and its
        # output read back.
        sed_expanders = [ROOT / "scripts/build-lightweight-packages.sh",
                         *sorted((ROOT / "tests/native-linux-package-upgrade").glob("*.sh"))]
        sed_checked = []
        for script in sed_expanders:
            text = script.read_text()
            if "s|\\${SYSTEMD_DIR}|" in text:
                sed_checked.append(script.relative_to(ROOT).as_posix())
                with self.subTest(script=str(script.relative_to(ROOT))):
                    self.assertTrue("s|\\${OPENRC_DIR}|" in text, "expands ${SYSTEMD_DIR} but not ${OPENRC_DIR}")
        self.assertIn("scripts/build-lightweight-packages.sh", sed_checked,
                      "vacuity guard: the release build's sed expander was found")

        harness_dir = ROOT / "tests/native-linux-package-upgrade"
        python_expanders = sorted(script for script in harness_dir.glob("*.py")
                                  if re.search(r"^from nfpm_packages import .*\bexpand\b", script.read_text(), re.M))
        self.assertEqual([script.name for script in python_expanders], ["nfpm-package-set.py"],
                         "the harnesses' Python expanders (a new one must be exercised below)")
        staging = self.work / "harness-staging"
        for directory in ("bin", "lib"):
            (staging / directory).mkdir(parents=True, exist_ok=True)
        output = self.work / "harness-agent-harbor.yaml"
        command = [sys.executable, str(python_expanders[0]), "expand", "agent-harbor",
                   self.variables["VERSION"], "x86_64", str(staging), str(output)]
        result = subprocess.run(command, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        expanded = output.read_text()
        self.assertNotIn("${", expanded, "nfpm-package-set.py left a placeholder unexpanded")
        self.assertIn(f"src: {INIT_SCRIPT}", expanded, "the harness config installs the repository's init script")
        self.assertIn("OPENRC_DIR", self.variables, "tests/lib/nfpm_packages.py stages OPENRC_DIR")


@unittest.skipUnless(os.environ.get("AH_OPENRC_CONTAINER_TEST") == "1",
                     "set AH_OPENRC_CONTAINER_TEST=1 to load the script with openrc-run in an alpine container")
class OpenRcServiceContainerTest(unittest.TestCase):
    IMAGE = "alpine:3.19"

    def test_openrc_loads_and_starts_the_script(self) -> None:
        if not shutil.which("docker"):
            raise AssertionError("docker is not on PATH")
        script = r"""
set -eu
apk add --quiet --no-progress openrc
addgroup -S agent-harbor
install -m 0755 /src/ah-fs-snapshots-daemon /etc/init.d/ah-fs-snapshots-daemon
# Stands in for the daemon: a file at --socket-path's value, its PID beside
# it as the daemon writes it, and a log of each SIGHUP it receives.
cat > /usr/bin/ah-fs-snapshots-daemon <<'STANDIN'
#!/bin/sh
: > "$2"
echo $$ > /run/agentharborfsd/ah-fs-snapshots-daemon.pid
trap 'echo hup >> /tmp/standin-hup' HUP
while :; do sleep 1 & wait $!; done
STANDIN
chmod 0755 /usr/bin/ah-fs-snapshots-daemon
# A container is not booted by OpenRC; this marker lets rc-service run.
mkdir -p /run/openrc && touch /run/openrc/softlevel
sh -n /etc/init.d/ah-fs-snapshots-daemon
/etc/init.d/ah-fs-snapshots-daemon describe
rc-update add ah-fs-snapshots-daemon default
rc-update -u
rc-service ah-fs-snapshots-daemon start
rc-service ah-fs-snapshots-daemon status
stat -c 'dir %a %U:%G' /run/agentharborfsd
sleep 1
test -e /run/agentharborfsd/ah-fs-snapshots-daemon
# Idle re-exec: the service started the daemon with --replace-via, and
# `upgrade` sends it SIGHUP through supervise-daemon.
tr '\0' ' ' < /proc/"$(cat /run/agentharborfsd/ah-fs-snapshots-daemon.pid)"/cmdline | grep -q -- '--replace-via /usr/bin/ah-fs-snapshots-daemon'
rc-service ah-fs-snapshots-daemon upgrade
sleep 2
test "$(grep -c hup /tmp/standin-hup)" = 1
echo upgrade-signalled
# A daemon without --replace-via (here: a PID file naming another process)
# gets no signal, and `upgrade` names the restart.
sleep 300 & other=$!
echo "$other" > /run/agentharborfsd/ah-fs-snapshots-daemon.pid
rc-service ah-fs-snapshots-daemon upgrade 2>&1 | grep -q 'rc-service ah-fs-snapshots-daemon restart'
sleep 2
test "$(grep -c hup /tmp/standin-hup)" = 1
kill "$other"
echo upgrade-without-flag-ok
rc-service ah-fs-snapshots-daemon stop
test ! -e /run/agentharborfsd/ah-fs-snapshots-daemon
# What packaging/nfpm/scripts/preremove.sh runs on removal. It exits 1 for
# each runlevel the service is not in, which the hook ignores; what matters
# is that no runlevel keeps the link.
rc-update --all del ah-fs-snapshots-daemon || true
test ! -e /etc/runlevels/default/ah-fs-snapshots-daemon
echo openrc-container-ok
"""
        created = subprocess.run(
            ["docker", "create", "-v", f"{INIT_SCRIPT.parent}:/src:ro", self.IMAGE, "sh", "-c", script],
            capture_output=True, text=True, check=True)
        container = created.stdout.strip()
        try:
            result = subprocess.run(["docker", "start", "-a", container], capture_output=True, text=True)
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 0, output)
            self.assertIn("dir 750 root:agent-harbor", output)
            self.assertIn("upgrade-signalled", output)
            self.assertIn("upgrade-without-flag-ok", output)
            self.assertIn("openrc-container-ok", output)
        finally:
            subprocess.run(["docker", "rm", "-f", container], capture_output=True, check=False)


if __name__ == "__main__":
    unittest.main()
