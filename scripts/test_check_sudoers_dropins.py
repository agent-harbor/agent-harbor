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
and `KprobeHelperTest` the helper's argument validation.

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


class CheckerControlsTest(unittest.TestCase):
    """Each refusal, on a fragment that must fail; and a fragment that must pass."""

    FORBIDDEN = ["/home/dev/src/agent-harbor", "/home/dev"]

    def refused(self, text: str) -> list[tuple[int, str]]:
        problems = checker.check_text(text, self.FORBIDDEN)
        self.assertNotEqual(problems, [], f"accepted:\n{text}")
        return problems

    def test_repo_path_is_refused(self) -> None:
        self.refused("dev ALL=(root) NOPASSWD: /home/dev/src/agent-harbor/scripts/start-ah-fs-snapshots-daemon.sh start\n")

    def test_env_keep_is_refused(self) -> None:
        self.refused(
            f'Cmnd_Alias A = {PREFIX}/x/w start\nDefaults!A env_keep += "AH_DEV_MODE"\ndev ALL=(root) NOPASSWD: A\n'
        )

    def test_setenv_tag_is_refused(self) -> None:
        self.refused(f"dev ALL=(root) SETENV: NOPASSWD: {PREFIX}/x/w start\n")

    def test_open_arguments_for_tracers_and_readers_are_refused(self) -> None:
        for command in ("/usr/bin/perf", "/usr/bin/bpftrace", "/usr/bin/cat", "/usr/bin/ls", "/usr/bin/dmesg *"):
            self.refused(f"Cmnd_Alias A = /usr/bin/true \"\", {command}\ndev ALL=(root) NOPASSWD: A\n")

    def test_tags_are_sticky_and_aliases_expand(self) -> None:
        problems = self.refused(
            "Cmnd_Alias INNER = /home/dev/bin/tool x\nCmnd_Alias OUTER = INNER\n"
            "dev ALL=(root) NOPASSWD: /usr/bin/true \"\", \\\n  OUTER\n"
        )
        self.assertTrue(any("/home/dev/bin/tool" in reason for _, reason in problems), problems)

    def test_all_and_wildcard_paths_are_refused(self) -> None:
        self.refused("dev ALL=(root) NOPASSWD: ALL\n")
        self.refused("dev ALL=(root) NOPASSWD: /usr/bin/*\n")

    def test_installed_helper_needs_a_literal_subcommand(self) -> None:
        self.refused(f"dev ALL=(root) NOPASSWD: {PREFIX}/b/helper\n")
        self.refused(f"dev ALL=(root) NOPASSWD: {PREFIX}/b/helper *\n")

    def test_password_rules_and_fixed_commands_pass(self) -> None:
        text = (
            f"Cmnd_Alias A = {PREFIX}/i/w start, {PREFIX}/i/w stop, {PREFIX}/b/h install *, /usr/bin/dmesg \"\"\n"
            "dev ALL=(root) NOPASSWD: A\n"
            "dev ALL=(root) /usr/bin/perf\n"
        )
        self.assertEqual(checker.check_text(text, self.FORBIDDEN), [])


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
