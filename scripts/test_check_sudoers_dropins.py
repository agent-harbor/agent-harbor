#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for scripts/check_sudoers_dropins.py and the drop-ins it guards.

`GeneratedDropInsTest` renders the drop-ins of
scripts/manage-agent-iteration-sudoers.sh and scripts/manage-bpf-debug-sudoers.sh
in a sandbox (a stand-in daemonctl, stand-in tracers on PATH, no sudo) and
requires the checker to accept them. A tree whose installers predate their
`render` action is read through `enable` with a stand-in `sudo` that captures
the drop-in instead of installing it, so the same test can judge an older
tree. `CheckerControlsTest` proves each refusal on a fragment that must fail,
`ReviewGapsTest` that the sudoers forms the earlier checker let through are
refused, and `KprobeHelperTest` the helper's argument validation.

Run: python3 -m unittest scripts/test_check_sudoers_dropins.py
Each run writes its subprocess output to target/test-logs/; a failure names
the log.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "scripts"))

import check_sudoers_dropins as checker  # noqa: E402

LOG_DIR = REPO / "target" / "test-logs"
LOG_FILE = LOG_DIR / f"sudoers-dropins-{os.getpid()}-{time.time_ns()}.log"
WORKSPACE_ID = "agent-harbor-1a2b3c4d"
PREFIX = "/usr/local/libexec/agent-harbor"
# The installed commands the generated drop-ins name (the checker's allowlist).
ITER = f"{PREFIX}/iteration-x/ah-iteration-daemon"
KPROBE = f"{PREFIX}/bpf-debug-x/ah-tracefs-kprobe"


def log(text: str) -> None:
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    with LOG_FILE.open("a", encoding="utf-8") as handle:
        handle.write(text.rstrip("\n") + "\n")


def write_exe(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    path.chmod(0o755)


class Sandbox:
    """A stand-in daemonctl, stand-in tracers on PATH and a capturing sudo."""

    def __init__(self) -> None:
        self.root = Path(tempfile.mkdtemp(prefix="sudoers-dropins-"))
        self.target = self.root / "target"
        self.capture = self.root / "capture"
        self.capture.mkdir()
        write_exe(
            self.target / "release" / "ah-fs-snapshots-daemonctl",
            "#!/bin/sh\n"
            "case \"$1\" in\n"
            f"print-socket-path) echo /run/user/1000/agentharborfsd/{WORKSPACE_ID}/ah-fs-snapshots-daemon ;;\n"
            f"print-fuse-runtime-dir) echo /run/user/1000/agentharborfs-fuse-{WORKSPACE_ID} ;;\n"
            f"print-log-dir) echo /home/dev/.cache/agent-harbor/logs/{WORKSPACE_ID} ;;\n"
            f"print-mount-point) echo /run/user/1000/agentharborfs-{WORKSPACE_ID} ;;\n"
            "*) exit 1 ;;\n"
            "esac\n",
        )
        # Tracers a developer's dev shell may put on PATH (developer-owned).
        for tool in ("perf", "bpftrace", "bpftool", "trace-cmd"):
            write_exe(self.root / "fakebin" / tool, "#!/bin/sh\nexit 0\n")
        # Never escalates; keeps what an installer writes to /etc/sudoers.d.
        write_exe(
            self.root / "stubbin" / "sudo",
            "#!/usr/bin/env bash\n"
            'echo "sudo $*" >>"$CAPTURE_DIR/sudo.log"\n'
            'if [ "${1:-}" = install ] && [ $# -ge 2 ]; then\n'
            '  src="${@: -2:1}"; dest="${@: -1}"\n'
            '  case "$dest" in /etc/sudoers.d/*) [ -f "$src" ] && cp -- "$src" "$CAPTURE_DIR/${dest##*/}" ;; esac\n'
            "fi\n"
            "exit 0\n",
        )

    def env(self, with_stub_sudo: bool = False) -> dict[str, str]:
        env = dict(os.environ)
        # Daemon settings the installer pins; a test sets them itself.
        for name in ("AGENTHARBORFS_FUSE_BACKSTORE", "AGENTHARBORFS_FUSE_HOSTFS_ROOT"):
            env.pop(name, None)
        path = f"{self.root / 'fakebin'}:{env.get('PATH', '/usr/bin:/bin')}"
        if with_stub_sudo:
            path = f"{self.root / 'stubbin'}:{path}"
        env.update(
            PATH=path,
            CARGO_TARGET_DIR=str(self.target),
            CAPTURE_DIR=str(self.capture),
            SUDO_USER="dev",
            SUDO_UID="1000",
            SUDO_GID="1000",
            HOME=str(self.root / "home"),
        )
        return env

    def cleanup(self) -> None:
        shutil.rmtree(self.root, ignore_errors=True)


def run(cmd: list[str], env: dict[str, str]) -> subprocess.CompletedProcess:
    proc = subprocess.run(cmd, cwd=REPO, env=env, capture_output=True, text=True, timeout=120)
    log(f"$ {' '.join(cmd)}\n[exit {proc.returncode}]\n{proc.stdout}{proc.stderr}")
    return proc


def generated_drop_in(sandbox: Sandbox, script: str) -> str:
    """The drop-in `script` installs: from `render`, else captured from `enable`."""
    proc = run(["bash", str(REPO / "scripts" / script), "render"], sandbox.env())
    if proc.returncode == 0:
        return proc.stdout
    if proc.returncode != 64:
        raise AssertionError(f"{script} render failed ({proc.returncode}); see {LOG_FILE}")
    shutil.rmtree(sandbox.capture)
    sandbox.capture.mkdir()
    run(["bash", str(REPO / "scripts" / script), "enable"], sandbox.env(with_stub_sudo=True))
    captured = sorted(p for p in sandbox.capture.iterdir() if p.name != "sudo.log")
    if len(captured) != 1:
        raise AssertionError(f"{script} enable wrote {len(captured)} drop-ins; see {LOG_FILE}")
    return captured[0].read_text(encoding="utf-8")


class GeneratedDropInsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.sandbox = Sandbox()
        self.addCleanup(self.sandbox.cleanup)
        self.forbidden = checker.forbidden_dirs([str(REPO)], [str(self.sandbox.root), "/home/dev"])

    def check(self, script: str) -> str:
        text = generated_drop_in(self.sandbox, script)
        log(f"--- {script} drop-in ---\n{text}")
        problems = checker.check_text(text, self.forbidden)
        self.assertEqual(
            problems,
            [],
            f"{script} generates a drop-in the checker refuses (log: {LOG_FILE}):\n"
            + "\n".join(f"  line {n}: {r}" for n, r in problems),
        )
        return text

    def test_iteration_drop_in_passes(self) -> None:
        text = self.check("manage-agent-iteration-sudoers.sh")
        wrapper = f"{PREFIX}/iteration-{WORKSPACE_ID}/ah-iteration-daemon"
        self.assertIn(f"{wrapper} start, {wrapper} stop, {wrapper} restart", text)
        self.assertIn("dev ALL=(root) NOPASSWD: AH_ITER_AGENT_HARBOR_1A2B3C4D", text)

    def test_bpf_drop_in_passes(self) -> None:
        text = self.check("manage-bpf-debug-sudoers.sh")
        self.assertIn(f"{PREFIX}/bpf-debug-{WORKSPACE_ID}/ah-tracefs-kprobe install *", text)
        self.assertNotIn(str(self.sandbox.root), text, "a developer-owned tracer reached the drop-in")

    def test_drop_ins_pass_visudo(self) -> None:
        visudo = shutil.which("visudo") or next(
            (p for p in ("/usr/sbin/visudo", "/sbin/visudo") if os.access(p, os.X_OK)), None
        )
        if visudo is None:
            self.skipTest("NOT RUN: visudo is not installed")
        for script in ("manage-agent-iteration-sudoers.sh", "manage-bpf-debug-sudoers.sh"):
            path = self.sandbox.root / f"{script}.sudoers"
            path.write_text(generated_drop_in(self.sandbox, script), encoding="utf-8")
            proc = subprocess.run([visudo, "-cf", str(path)], capture_output=True, text=True, timeout=60)
            log(f"$ visudo -cf {path}\n[exit {proc.returncode}]\n{proc.stdout}{proc.stderr}")
            self.assertEqual(proc.returncode, 0, f"visudo refuses {script}'s drop-in; see {LOG_FILE}")

    def test_iteration_wrapper_pins_path_and_arguments(self) -> None:
        proc = run(
            ["bash", str(REPO / "scripts" / "manage-agent-iteration-sudoers.sh"), "render-wrapper"],
            self.sandbox.env(),
        )
        if proc.returncode == 64:
            self.skipTest("this tree's installer has no render-wrapper action")
        self.assertEqual(proc.returncode, 0, f"render-wrapper failed; see {LOG_FILE}")
        text = proc.stdout
        shebang = text.splitlines()[0]
        self.assertTrue(shebang.startswith("#!/") and "env" not in shebang, shebang)
        path_line = next(line for line in text.splitlines() if line.startswith("PATH="))
        for entry in path_line[len("PATH="):].split(":"):
            self.assertTrue(entry.startswith("/"), path_line)
            for bad in (str(REPO), str(self.sandbox.root), "dev-bin", "node_modules", "/home/"):
                self.assertNotIn(bad, entry, path_line)
        self.assertIn(f"/agentharborfsd/{WORKSPACE_ID}/ah-fs-snapshots-daemon", text)
        self.assertNotIn('"$@"', text, "the wrapper must not pass the caller's arguments on")
        self.assertIn('--no-build', text)


    def test_hostfs_root_in_checkout_or_home_is_refused(self) -> None:
        # Finding F8: with the hostfs backstore, the root FUSE host keeps the
        # mount's files under AGENTHARBORFS_FUSE_HOSTFS_ROOT; inside the
        # checkout (the default) or $HOME the developer controls them.
        # Falsifying mutation: make hostfs_root_ok return 0 unconditionally in
        # manage-agent-iteration-sudoers.sh; the first two renders then
        # succeed and this test fails.
        script = str(REPO / "scripts" / "manage-agent-iteration-sudoers.sh")
        home = self.sandbox.root / "home"
        for label, root in (("default (checkout)", None), ("$HOME", str(home / "hostfs"))):
            env = self.sandbox.env()
            env["AGENTHARBORFS_FUSE_BACKSTORE"] = "hostfs"
            env.pop("AGENTHARBORFS_FUSE_HOSTFS_ROOT", None)
            if root is not None:
                env["AGENTHARBORFS_FUSE_HOSTFS_ROOT"] = root
            proc = run(["bash", script, "render-wrapper"], env)
            if proc.returncode == 64:
                self.skipTest("this tree's installer has no render-wrapper action")
            self.assertNotEqual(proc.returncode, 0, f"accepted a hostfs root in the {label}; see {LOG_FILE}")
        env = self.sandbox.env()
        env.update(AGENTHARBORFS_FUSE_BACKSTORE="hostfs", AGENTHARBORFS_FUSE_HOSTFS_ROOT="/var/lib/ah-hostfs-test")
        proc = run(["bash", script, "render-wrapper"], env)
        self.assertEqual(proc.returncode, 0, f"refused a hostfs root outside the checkout and $HOME; see {LOG_FILE}")
        self.assertIn("export AGENTHARBORFS_FUSE_HOSTFS_ROOT=/var/lib/ah-hostfs-test", proc.stdout)
        env = self.sandbox.env()
        env.pop("AGENTHARBORFS_FUSE_BACKSTORE", None)
        proc = run(["bash", script, "render-wrapper"], env)
        self.assertEqual(proc.returncode, 0, f"render-wrapper failed; see {LOG_FILE}")
        self.assertNotIn("AGENTHARBORFS_FUSE_HOSTFS_ROOT", proc.stdout, "a hostfs root was pinned without the hostfs backstore")

    def test_iteration_wrapper_pins_the_root_state_directory(self) -> None:
        # Finding F1: root keeps its launch records in a root-owned
        # directory, never next to the developer's socket. Falsifying
        # mutation: drop the AH_ITERATION_STATE_DIR line from render_wrapper.
        proc = run(
            ["bash", str(REPO / "scripts" / "manage-agent-iteration-sudoers.sh"), "render-wrapper"],
            self.sandbox.env(),
        )
        if proc.returncode == 64:
            self.skipTest("this tree's installer has no render-wrapper action")
        self.assertEqual(proc.returncode, 0, f"render-wrapper failed; see {LOG_FILE}")
        # Not /run/agent-harbor: the enrollment daemon's RuntimeDirectory.
        state = "/private/var/run/agentharborfsd-iteration" if sys.platform == "darwin" else "/run/agentharborfsd-iteration"
        self.assertIn(f"export AH_ITERATION_STATE_DIR={state}/{WORKSPACE_ID}\n", proc.stdout)
        self.assertNotIn("/run/agent-harbor/", proc.stdout)


class CheckerControlsTest(unittest.TestCase):
    """Each refusal, on a fragment that must fail; and the generated shapes, which must pass.

    The checker accepts only the shapes the installers generate, so every
    other sudoers form is refused. The `ReviewGapsTest` cases are the forms
    the previous, parsing checker let through (each one granted passwordless
    root or kept the environment under sudo 1.9.15p5 in the review of
    review-ahsec-dev-sudoers-root-owned-scripts); a checker that parses
    sudoers again instead of matching the generated shapes lets them through.
    """

    FORBIDDEN = ["/home/dev/src/agent-harbor", "/home/dev"]

    def refused(self, text: str) -> list[tuple[int, str]]:
        problems = checker.check_text(text, self.FORBIDDEN)
        self.assertNotEqual(problems, [], f"accepted:\n{text}")
        return problems

    def test_repo_path_is_refused(self) -> None:
        self.refused("dev ALL=(root) NOPASSWD: /home/dev/src/agent-harbor/scripts/start-ah-fs-snapshots-daemon.sh start\n")
        self.refused(
            "Cmnd_Alias A = /home/dev/src/agent-harbor/scripts/start-ah-fs-snapshots-daemon.sh start\n"
            "dev ALL=(root) NOPASSWD: A\n"
        )

    def test_env_keep_is_refused(self) -> None:
        self.refused(
            f'Cmnd_Alias A = {ITER} start\nDefaults!A env_keep += "AH_DEV_MODE"\ndev ALL=(root) NOPASSWD: A\n'
        )

    def test_setenv_tag_is_refused(self) -> None:
        self.refused(f"Cmnd_Alias A = {ITER} start\ndev ALL=(root) SETENV: NOPASSWD: A\n")

    def test_open_arguments_for_tracers_and_readers_are_refused(self) -> None:
        for command in ("/usr/bin/perf", "/usr/bin/bpftrace", "/usr/bin/cat", "/usr/bin/ls", "/usr/bin/dmesg *"):
            self.refused(f"Cmnd_Alias A = /usr/bin/true \"\", {command}\ndev ALL=(root) NOPASSWD: A\n")

    def test_nested_aliases_are_refused_and_every_alias_is_checked(self) -> None:
        problems = self.refused(
            "Cmnd_Alias INNER = /home/dev/bin/tool x\nCmnd_Alias OUTER = INNER\ndev ALL=(root) NOPASSWD: OUTER\n"
        )
        self.assertTrue(any("/home/dev/bin/tool" in reason for _, reason in problems), problems)
        self.assertTrue(any("INNER" in reason for _, reason in problems), problems)

    def test_all_and_wildcard_paths_are_refused(self) -> None:
        self.refused("dev ALL=(root) NOPASSWD: ALL\n")
        self.refused("Cmnd_Alias A = /usr/bin/* \"\"\ndev ALL=(root) NOPASSWD: A\n")
        self.refused("Cmnd_Alias A = ALL\ndev ALL=(root) NOPASSWD: A\n")
        self.refused(f"Cmnd_Alias A = {ITER} start\nALL ALL=(root) NOPASSWD: A\n")

    def test_installed_helper_needs_a_literal_subcommand(self) -> None:
        self.refused(f"Cmnd_Alias A = {PREFIX}/b/helper\ndev ALL=(root) NOPASSWD: A\n")
        self.refused(f"Cmnd_Alias A = {PREFIX}/b/helper *\ndev ALL=(root) NOPASSWD: A\n")
        self.refused(f"Cmnd_Alias A = {PREFIX}/b/helper install * *\ndev ALL=(root) NOPASSWD: A\n")

    def test_undefined_alias_and_unknown_lines_are_refused(self) -> None:
        self.refused("dev ALL=(root) NOPASSWD: AH_NOT_DEFINED\n")
        self.refused(f"Cmnd_Alias A = {ITER} start\ndev ALL=(root) NOPASSWD: A\nsomething else\n")
        self.refused(f"Cmnd_Alias A = {ITER} start\ndev ALL=(root) /usr/bin/perf\n")
        self.refused(f"Cmnd_Alias A = {ITER} start\n@includedir /etc/sudoers.d\n")
        self.refused(f"Cmnd_Alias A = {ITER} start\n#include /tmp/x\n")

    def test_only_the_generated_commands_are_allowed(self) -> None:
        # Delta review D3: an allowlist, not a blocklist. Each of these takes
        # a job, a password or commands on stdin, or is an interpreter or
        # editor under a name a blocklist misses. Falsifying mutation: accept
        # any system tool not on a dangerous-tool list (the previous
        # NEVER_GRANTED check); these then pass and this test fails.
        for command in (
            "/usr/bin/python3.12",
            "/usr/bin/perl5.38.2",
            "/usr/bin/tclsh8.6",
            "/usr/bin/vim.basic",
            "/usr/bin/vim.tiny",
            "/usr/bin/crontab",
            "/usr/bin/at",
            "/usr/bin/openssl",
            "/usr/bin/passwd",
            "/usr/bin/tmux",
        ):
            self.refused(f'Cmnd_Alias A = {command} ""\ndev ALL=(root) NOPASSWD: A\n')
        # Installed commands: only the generated file names and subcommands.
        for member in (
            f"{PREFIX}/iteration-x/ah-iteration-daemon status",
            f"{PREFIX}/iteration-x/ah-iteration-daemon start *",
            f"{PREFIX}/iteration-x/other-helper start",
            f"{PREFIX}/bpf-debug-x/ah-iteration-daemon start",
            f"{PREFIX}/iteration-/ah-iteration-daemon start",
            f"{PREFIX}/bpf-debug-x/ah-tracefs-kprobe install",
            f"{PREFIX}/bpf-debug-x/ah-tracefs-kprobe list *",
            f"{PREFIX}/bpf-debug-x/ah-tracefs-kprobe exec *",
        ):
            self.refused(f"Cmnd_Alias A = {member}\ndev ALL=(root) NOPASSWD: A\n")

    def test_generated_shapes_pass(self) -> None:
        text = (
            "# Managed by 'just enable-agent-iteration-on-daemon' for worktree:\n"
            "#     /home/dev/src/agent-harbor\n"
            "#\n"
            f"Cmnd_Alias A = {ITER} start, {ITER} stop, {ITER} restart\n"
            "dev ALL=(root) NOPASSWD: A\n"
            "\n"
            f"Cmnd_Alias B = {KPROBE} list, {KPROBE} install *, /usr/bin/dmesg \"\", "
            '/run/current-system/sw/bin/dmesg ""\n'
            "dev ALL=(root) NOPASSWD: B\n"
        )
        self.assertEqual(checker.check_text(text, self.FORBIDDEN), [])


class ReviewGapsTest(unittest.TestCase):
    """Standard sudoers forms the previous checker accepted; each must be refused.

    Numbered as in finding F4 of review-ahsec-dev-sudoers-root-owned-scripts.
    Falsifying mutation: restore the previous parsing checker
    (`git show HEAD:scripts/check_sudoers_dropins.py`); cases 1-12 then pass
    the checker and this test fails.
    """

    W = f"{ITER}"

    def assert_refused(self, label: str, text: str) -> None:
        problems = checker.check_text(text, CheckerControlsTest.FORBIDDEN)
        log(f"review gap {label}: {problems}")
        self.assertNotEqual(problems, [], f"case {label} accepted:\n{text}")

    def test_01_runas_group_hides_the_rest_of_the_line(self) -> None:
        self.assert_refused("1", "dev ALL=(root:root) NOPASSWD: /bin/sh\n")
        self.assert_refused("1a", f"Cmnd_Alias A = {self.W} start\ndev ALL=(root:root) NOPASSWD: A\n")

    def test_02_all_all(self) -> None:
        self.assert_refused("2", "dev ALL=(ALL:ALL) NOPASSWD: ALL\n")

    def test_03_digest(self) -> None:
        self.assert_refused("3", f"dev ALL=(root) NOPASSWD: sha256:{'0' * 64} /usr/bin/true, NOPASSWD: /bin/sh\n")
        self.assert_refused("3a", f"Cmnd_Alias A = sha256:{'0' * 64} {self.W} start\ndev ALL=(root) NOPASSWD: A\n")

    def test_04_uid_runas_read_as_a_comment(self) -> None:
        self.assert_refused("4", "dev ALL=( #0 ) NOPASSWD: /bin/sh\n")
        self.assert_refused("4a", f"Cmnd_Alias A = {self.W} start\ndev ALL=( #0 ) NOPASSWD: A\n")

    def test_05_spaced_option(self) -> None:
        self.assert_refused("5", "dev ALL=(root) TIMEOUT = 1h NOPASSWD: /bin/sh\n")
        self.assert_refused("5a", f"Cmnd_Alias A = {self.W} start\ndev ALL=(root) TIMEOUT = 1h NOPASSWD: A\n")

    def test_06_negated_alias(self) -> None:
        self.assert_refused("6", "Cmnd_Alias AH_X = !ALL\ndev ALL=(root) NOPASSWD: !AH_X\n")
        self.assert_refused("6a", f"Cmnd_Alias A = {self.W} start, !/bin/sh \"\"\ndev ALL=(root) NOPASSWD: A\n")

    def test_07_dot_dot_path(self) -> None:
        self.assert_refused("7", 'Cmnd_Alias A = /usr/bin/../../home/dev/evil ""\ndev ALL=(root) NOPASSWD: A\n')
        self.assert_refused("7a", f"Cmnd_Alias A = {PREFIX}/../../../home/dev/w start\ndev ALL=(root) NOPASSWD: A\n")
        self.assert_refused("7b", 'Cmnd_Alias A = /usr/bin/./dmesg ""\ndev ALL=(root) NOPASSWD: A\n')

    def test_08_shells_editors_and_pagers_whatever_their_arguments(self) -> None:
        for command in ('/bin/bash ""', '/usr/bin/vim ""', "/usr/bin/vim /etc/motd", '/usr/bin/less ""', '/usr/bin/python3 ""'):
            self.assert_refused(f"8 {command}", f"Cmnd_Alias A = {command}\ndev ALL=(root) NOPASSWD: A\n")

    def test_09_defaults_not_authenticate(self) -> None:
        self.assert_refused("9", "Defaults:dev !authenticate\ndev ALL=(root) ALL\n")
        self.assert_refused("9a", f"Defaults:dev !authenticate\nCmnd_Alias A = {self.W} start\ndev ALL=(root) NOPASSWD: A\n")

    def test_10_continuation_with_trailing_space(self) -> None:
        self.assert_refused(
            "10",
            f'Cmnd_Alias A = {self.W} start\nDefaults lecture=never, \\ \nenv_keep += "X"\ndev ALL=(root) NOPASSWD: A\n',
        )
        self.assert_refused("10a", f"Cmnd_Alias A = {self.W} start, \\\n  /bin/sh\ndev ALL=(root) NOPASSWD: A\n")

    def test_11_defaults_with_space_after_colon(self) -> None:
        self.assert_refused("11", f'Cmnd_Alias A = {self.W} start\nDefaults: dev env_keep += "X"\ndev ALL=(root) NOPASSWD: A\n')

    def test_12_env_check(self) -> None:
        self.assert_refused("12", f'Cmnd_Alias A = {self.W} start\nDefaults env_check += "X"\ndev ALL=(root) NOPASSWD: A\n')

    def test_chroot_runchroot_and_logfile(self) -> None:
        self.assert_refused("CHROOT", f"Cmnd_Alias A = {self.W} start\ndev ALL=(root) CHROOT=* NOPASSWD: A\n")
        self.assert_refused("runchroot", f"Cmnd_Alias A = {self.W} start\nDefaults runchroot=*\ndev ALL=(root) NOPASSWD: A\n")
        self.assert_refused(
            "logfile", f"Cmnd_Alias A = {self.W} start\nDefaults logfile=/etc/ld.so.preload\ndev ALL=(root) NOPASSWD: A\n"
        )

    def test_unparsable_bytes_fail_closed(self) -> None:
        self.assert_refused("CR", f"Cmnd_Alias A = {self.W} start\r\ndev ALL=(root) NOPASSWD: A\n")
        self.assert_refused("VT", f"Cmnd_Alias A = {self.W} start\x0bdev ALL=(root) NOPASSWD: /bin/sh\ndev ALL=(root) NOPASSWD: A\n")
        self.assert_refused("non-ASCII", f"Cmnd_Alias A = {self.W} st\u00e4rt\ndev ALL=(root) NOPASSWD: A\n")


class KprobeHelperTest(unittest.TestCase):
    """scripts/ah-tracefs-kprobe.sh accepts only allowlisted, memory-free probes."""

    HELPER = REPO / "scripts" / "ah-tracefs-kprobe.sh"

    def validate(self, name: str, definition: str) -> int:
        # Only the helper's validation functions, never its tracefs writes.
        program = (
            "source <(sed -n '/^validate_name() {/,/^case \"\\$ACTION\" in/p' \"$1\" | sed '$d')\n"
            'validate_name "$2" && validate_definition "$2" "$3"\n'
        )
        proc = subprocess.run(
            ["bash", "-c", program, "bash", str(self.HELPER), name, definition],
            capture_output=True,
            text=True,
            timeout=60,
        )
        log(f"validate {name!r} {definition!r}: exit {proc.returncode}\n{proc.stderr}")
        return proc.returncode

    def test_documented_probes_are_accepted(self) -> None:
        for name, definition in (
            ("fio", "r:fio fuse_file_io_open $retval"),
            ("fus", "r:fus fuse_inode_uncached_io_start $retval"),
            ("fcio", "r:fcio fuse_file_cached_io_open $retval"),
            ("fpo", "p:fpo fuse_passthrough_open $arg1:x64 c=$comm"),
        ):
            self.assertEqual(self.validate(name, definition), 0, definition)

    def test_symbols_outside_the_allowlist_are_refused(self) -> None:
        # Each passes the character filter and the fetch-argument checks, so
        # only the symbol allowlist refuses it. Falsifying mutation: in
        # validate_definition, `ok=0` -> `ok=1` (allowlist off); these then
        # exit 0 and this test fails.
        for name, definition in (
            ("x", "p:x commit_creds $arg1"),
            ("x", "r:x commit_creds $retval"),
            ("x", "r:x fuse_file_io_ope $retval"),
            ("x", "r:x fuse_file_io_openx $retval"),
            ("x", "r:x xfuse_file_io_open $retval"),
        ):
            self.assertEqual(self.validate(name, definition), 64, definition)

    def test_other_symbols_and_memory_reads_are_refused(self) -> None:
        for name, definition in (
            ("x", "p:x vfs_read buf=+0(%si):string x_fuse_backing_open=%di"),
            ("x", "p:x commit_creds fuse_open"),
            ("x", "p:x fuse_open +0(%di):u64"),
            ("x", "p:x fuse_open $comm:string"),
            ("x", "p:x fuse_open $retval"),
            ("x", "r:y fuse_open $retval"),
            ("x", "r:x fuse_open+4 $retval"),
            ("x", "r:x fuse_open @jiffies"),
            ("x", "r:x fuse_open $retval\np:z commit_creds"),
        ):
            self.assertEqual(self.validate(name, definition), 64, definition)

    def test_refused_install_writes_nothing(self) -> None:
        # A definition every version of the helper refuses, so the real script
        # never reaches its tracefs write here, whichever tree this runs on.
        proc = subprocess.run(
            ["bash", str(self.HELPER), "install", "x", "q:x fuse_open"],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 64, proc.stderr)
        self.assertNotIn("Installed kprobe", proc.stdout)


if __name__ == "__main__":
    unittest.main()
