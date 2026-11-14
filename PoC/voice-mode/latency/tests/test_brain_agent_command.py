# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""How the brain bench's brain reaches its agent (VMP-M5, 2026-11-12: the
brain may drive Claude Code through Agent Harbor's ACP server, which selects
the account before it starts the adapter; agent-harbor specs/ACP.md,
"Credentials").

- brain_bench.start_brain passes --brain-ah-acp-server and
  --brain-agent-command through to brain/run.sh, and passes nothing extra
  by default.
- brain/run.sh --ah-acp-server starts `ah agent access-point` on a private
  socket as its own child, waits for the socket, gives brain.py
  `--agent-command "<ah> acp server --endpoint <socket> --daemonize disabled"`
  instead of the flag, and stops the server when the brain ends.

What is real: brain_bench.start_brain and stop_brain, and brain/run.sh
itself (its argument handling, the server's lifetime and the socket wait).

Doubles, and why each is justified:
- brain/run.sh, in the start_brain tests, is replaced by a script that
  records its argv and reports a port: what is under test is the argv the
  bench builds, and the real run.sh would start a real Claude Code session.
- In the run.sh test, `uv` (which would run brain.py and its adapter),
  `ah` (which would be the real ACP server, needing an account) and
  `claude-code-acp` (only checked for on PATH) are stand-ins on PATH that
  record what they were given; the ah stand-in listens on the socket it was
  told, as the server does. VOICE_POC_SHELL marks the dev shell active, so
  run.sh does not enter the real one.
"""

import argparse
import json
import os
import signal
import socket
import stat
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import brain_bench  # noqa: E402

RUN_SH = HERE.parents[1] / "brain" / "run.sh"


def executable(path, text):
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def recorded_argv(tmp_path, monkeypatch, **options):
    """The argv start_brain gives brain/run.sh for bench `options`."""
    record = tmp_path / "argv.json"
    # start_brain runs `bash <run.sh>`, so the stand-in is a shell script.
    recorder = tmp_path / "record_argv.py"
    recorder.write_text(f"""import json, sys, time
argv = sys.argv[1:]
json.dump(argv, open({str(record)!r}, "w"))
open(argv[argv.index("--port-file") + 1], "w").write("1")
time.sleep(30)
""")
    fake_run = executable(tmp_path / "run.sh", f'#!/usr/bin/env bash\nexec "{sys.executable}" "{recorder}" "$@"\n')
    monkeypatch.setattr(brain_bench, "BRAIN_RUN", fake_run)
    args = argparse.Namespace(workspace=tmp_path, brain_start_wait=30, **options)
    proc, url, _ = brain_bench.start_brain(False, tmp_path / "brain.log", tmp_path / "port", args)
    try:
        assert url == "http://127.0.0.1:1"
        return json.loads(record.read_text())
    finally:
        brain_bench.stop_brain(proc)


def test_the_default_brain_runs_its_own_adapter(tmp_path, monkeypatch):
    argv = recorded_argv(tmp_path, monkeypatch)
    assert "--ah-acp-server" not in argv
    assert "--agent-command" not in argv
    assert argv[:2] == ["--responder", "none"]


def test_the_brain_can_go_through_ah_acp_server(tmp_path, monkeypatch):
    argv = recorded_argv(tmp_path, monkeypatch, brain_ah_acp_server=True, brain_agent_command=None)
    assert argv.count("--ah-acp-server") == 1
    assert "--agent-command" not in argv


def test_an_agent_command_is_passed_through(tmp_path, monkeypatch):
    argv = recorded_argv(tmp_path, monkeypatch, brain_ah_acp_server=False,
                         brain_agent_command="ah acp server --endpoint /tmp/x.sock --daemonize disabled")
    i = argv.index("--agent-command")
    assert argv[i + 1] == "ah acp server --endpoint /tmp/x.sock --daemonize disabled"


class RunShWorld:
    """brain/run.sh --ah-acp-server with stand-ins on PATH for `uv`, `ah` and
    `claude-code-acp`. `uv_behaviour` is the stand-in brain's: "exit 0",
    "exit 3" or "sleep"; `ah_listens` whether the stand-in server binds its
    socket or exits at once."""

    def __init__(self, tmp_path, uv_behaviour="exit 0", ah_listens=True):
        self.bin_dir = tmp_path / "bin"
        self.bin_dir.mkdir()
        self.ah_record = tmp_path / "ah.json"
        self.uv_record = tmp_path / "uv.json"
        executable(self.bin_dir / "claude-code-acp", "#!/bin/sh\nexit 0\n")
        listen = ("server = socket.socket(socket.AF_UNIX)\n"
                  "server.bind(argv[argv.index('--acp-uds') + 1])\n"
                  "server.listen(1)\n"
                  "time.sleep(60)\n") if ah_listens else "sys.exit(2)\n"
        executable(self.bin_dir / "ah", f"""#!{sys.executable}
import json, os, signal, socket, sys, time
argv = sys.argv[1:]
json.dump({{"argv": argv, "pid": os.getpid()}}, open({str(self.ah_record)!r}, "w"))
{listen}""")
        end = {"exit 0": "sys.exit(0)", "exit 3": "sys.exit(3)", "sleep": "time.sleep(60)"}[uv_behaviour]
        executable(self.bin_dir / "uv", f"""#!{sys.executable}
import json, os, sys, time
argv = sys.argv[1:]
socket_path = argv[argv.index("--agent-command") + 1].split("--endpoint ")[1].split()[0]
json.dump({{"argv": argv, "socket_listening": os.path.exists(socket_path), "pid": os.getpid()}},
          open({str(self.uv_record)!r}, "w"))
{end}
""")
        # A short TMPDIR: the server's socket path must fit a Unix socket
        # address (104 bytes on macOS), which pytest's tmp_path may not.
        self.short_tmp = tempfile.mkdtemp(prefix="bac", dir="/tmp")
        self.env = dict(os.environ, PATH=f"{self.bin_dir}:{os.environ['PATH']}",
                        VOICE_POC_SHELL="voice-mode", HOME=str(tmp_path), TMPDIR=self.short_tmp)
        self.argv = ["bash", str(RUN_SH), "--ah-acp-server", "--responder", "none", "--trace"]

    def run(self):
        return subprocess.run(self.argv, env=self.env, capture_output=True, text=True, timeout=60)

    def start(self):
        return subprocess.Popen(self.argv, env=self.env, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True)

    def wait_for(self, path):
        deadline = time.time() + 30
        while not path.exists():
            assert time.time() < deadline, f"{path} never appeared"
            time.sleep(0.05)
        # The stand-in writes the record before it does anything else.
        time.sleep(0.2)
        return json.loads(path.read_text())

    def assert_nothing_left(self):
        """The server, and the brain if it ran, are gone, and the socket
        directory is removed."""
        pids = [json.loads(record.read_text())["pid"]
                for record in (self.ah_record, self.uv_record) if record.exists()]
        assert pids, "the server was started"
        deadline = time.time() + 10
        for pid in pids:
            while True:
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                if time.time() > deadline:
                    os.kill(pid, signal.SIGKILL)
                    pytest.fail(f"process {pid} outlived run.sh")
                time.sleep(0.1)
        assert os.listdir(self.short_tmp) == [], "the server's socket directory is removed"

    def close(self):
        shutil.rmtree(self.short_tmp, ignore_errors=True)


def test_run_sh_starts_and_stops_the_ah_acp_server(tmp_path):
    world = RunShWorld(tmp_path)
    try:
        done = world.run()
        assert done.returncode == 0, done.stderr
        world.assert_nothing_left()
    finally:
        world.close()

    uv = json.loads(world.uv_record.read_text())
    assert uv["socket_listening"], "brain.py started before the server listened"
    assert "--ah-acp-server" not in uv["argv"], "run.sh's own flag is not brain.py's"
    assert uv["argv"][-2] == "--agent-command"
    command = uv["argv"][-1].split()
    socket_path = command[command.index("--endpoint") + 1]
    assert command == ["ah", "acp", "server", "--endpoint", socket_path, "--daemonize", "disabled"], \
        "no daemon may be spawned"
    assert uv["argv"][3:7] == ["brain.py", "--responder", "none", "--trace"]

    ah = json.loads(world.ah_record.read_text())
    assert ah["argv"] == ["agent", "access-point", "--acp-uds", socket_path,
                          "--acp-standard-agents", "false", "--fs-snapshots", "disable",
                          "--acp-agent-cmd", "claude-code-acp"]


def test_run_sh_stops_the_server_when_the_brain_fails(tmp_path):
    world = RunShWorld(tmp_path, uv_behaviour="exit 3")
    try:
        done = world.run()
        assert done.returncode == 3, "run.sh exits with the brain's status"
        world.assert_nothing_left()
    finally:
        world.close()


@pytest.mark.parametrize("sig, status", [(signal.SIGTERM, 143), (signal.SIGINT, 130)])
def test_run_sh_stops_the_server_and_the_brain_when_it_is_stopped(tmp_path, sig, status):
    world = RunShWorld(tmp_path, uv_behaviour="sleep")
    try:
        proc = world.start()
        world.wait_for(world.uv_record)
        proc.send_signal(sig)
        proc.communicate(timeout=30)
        assert proc.returncode == status
        world.assert_nothing_left()
    finally:
        world.close()


def test_run_sh_fails_when_the_server_does_not_listen(tmp_path):
    world = RunShWorld(tmp_path, ah_listens=False)
    try:
        done = world.run()
        assert done.returncode == 1
        assert "exited before listening" in done.stderr
        assert not world.uv_record.exists(), "the brain is not started"
        world.assert_nothing_left()
    finally:
        world.close()
