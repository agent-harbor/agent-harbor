# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""How the brain bench's brain reaches its agent (VMP-M5, 2026-11-12: the
brain may drive Claude Code through Agent Harbor's ACP server, which selects
the account before it starts the adapter; agent-harbor specs/ACP.md,
"Credentials").

- brain_bench.start_brain passes --brain-ah-acp-server and
  --brain-agent-command through to brain/run.sh, and passes nothing extra
  by default.
- brain/run.sh --ah-acp-server gives brain.py
  `--agent-command "brain/ah-acp-agent.sh <ah> <adapter>"` instead of the
  flag. brain.py starts that script as its agent; it starts
  `ah agent access-point` on a private socket, relays the brain's ACP to it
  through `ah acp server --endpoint <socket> --daemonize disabled`, and stops
  the access point when the brain ends, however it ends.
- The access point is started with the environment brain.py gives its agent,
  so the adapter it spawns gets the brain's Claude Code telemetry (--trace)
  and the brain's turns have model telemetry (2026-11-14, m1-mini: before,
  run.sh started the access point ahead of brain.py, every answering turn
  had none and the bench rejected every run; VMP-M5 Implementation Details,
  Q11).
  Two brains at once each get their own access point and their own telemetry.

What is real: brain_bench.start_brain and stop_brain; brain/run.sh and
brain/ah-acp-agent.sh themselves (argument handling, the access point's
lifetime, the socket wait, the relay's stdio); brain.py as its own process
with --trace (its AcpAgent, warm-up, /v1/brain/events, /v1/brain/trace and
OpenTelemetry receiver).

Doubles, and why each is justified:
- brain/run.sh, in the start_brain tests, is replaced by a script that
  records its argv and reports a port: what is under test is the argv the
  bench builds, and the real run.sh would start a real Claude Code session.
- In the run.sh tests, `ah` is a stand-in on PATH (and AH_BIN names it
  explicitly, so an AH_BIN exported by the caller cannot pick the real one):
  the real access point needs a signed-in account and starts Claude Code.
  The stand-in does what the brain's route relies on, as the real one does
  it at 3c47e4a61: `agent access-point` listens on the socket it is told and
  starts its --acp-agent-cmd for a connection with its own environment, in
  the adapter's own process group (crates/ah-agents/src/agent_init.rs,
  spawn_and_initialize), and SIGTERM ends it at once without signalling
  that group, as a released ah up to 0.6.17 does. A current access point
  retires its adapters on SIGTERM (agent-harbor specs/ACP.md, "Adapter
  Process Lifetime"); the stand-in keeps the older behaviour, the case in
  which the script relies on the adapter alone. `acp server --endpoint` relays stdio to that socket and, like
  the real one (crates/ah-cli/src/acp.rs, forward_uds_with_io), does not
  end when its input closes. Each records its argv, its pid and its
  parent's, and the access point the telemetry variables each adapter was
  started with.
- The adapter is conductor/tests/fake_acp_agent.py, in place of Claude Code
  behind claude-agent-acp (no real model may run in a test): it posts the
  api_request log event Claude Code would, to the endpoint in its own
  environment, so the brain's trace shows whether the telemetry arrived.
  Like claude-agent-acp it exits when its standard input closes, which is
  the only thing that ends an adapter once its access point is gone; so
  every test that checks nothing is left running also checks that the
  adapters end with the access point.
- `uv` is a stand-in that records its argv and runs brain.py with this
  Python (brain.py needs only the standard library with --responder none),
  or exits 3 as a failing brain; `claude-code-acp` is only checked for on
  PATH. VOICE_POC_SHELL marks the dev shell active, so run.sh does not enter
  the real one.
"""

import argparse
import json
import os
import shlex
import signal
import stat
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import brain_bench  # noqa: E402

RUN_SH = HERE.parents[1] / "brain" / "run.sh"
AGENT_SH = HERE.parents[1] / "brain" / "ah-acp-agent.sh"
FAKE_AGENT = HERE.parents[1] / "conductor" / "tests" / "fake_acp_agent.py"
sys.path.insert(0, str(HERE.parents[1] / "brain"))
import telemetry  # noqa: E402

# The variables brain.py --trace gives its agent (telemetry.claude_code_env).
TELEMETRY_KEYS = sorted(telemetry.claude_code_env("x"))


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



# The `ah` stand-in: `agent access-point` and `acp server`, as described in
# the module docstring. RECORD is a JSON-lines file.
FAKE_AH = r"""
import json, os, shlex, signal, socket, subprocess, sys, threading
RECORD = {record!r}
TELEMETRY_KEYS = {keys!r}
LISTEN = {listen!r}
argv = sys.argv[1:]

def record(**entry):
    with open(RECORD, "a") as f:
        f.write(json.dumps(dict(entry, pid=os.getpid(), ppid=os.getppid())) + "\n")

def pump(src, dst):
    try:
        while True:
            data = src.read1(65536) if hasattr(src, "read1") else src.read(65536)
            if not data:
                break
            dst.write(data)
            dst.flush()
    except (OSError, ValueError):
        pass

if argv[:2] == ["agent", "access-point"]:
    record(role="access-point", argv=argv)
    if not LISTEN:
        sys.exit(2)
    # No SIGTERM or SIGINT handler and no retirement of the adapters'
    # process groups, as in a released access point up to ah 0.6.17: a signal
    # ends this process at once, and an adapter ends only when its standard
    # input closes.
    signal.signal(signal.SIGINT, signal.SIG_DFL)
    server = socket.socket(socket.AF_UNIX)
    server.bind(argv[argv.index("--acp-uds") + 1])
    server.listen(4)
    command = shlex.split(argv[argv.index("--acp-agent-cmd") + 1])
    while True:
        conn, _ = server.accept()
        adapter = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   start_new_session=True)
        record(role="adapter", adapter_pid=adapter.pid,
               env={{k: os.environ.get(k) for k in TELEMETRY_KEYS}})
        reader, writer = conn.makefile("rb"), conn.makefile("wb")
        threading.Thread(target=pump, args=(reader, adapter.stdin), daemon=True).start()
        threading.Thread(target=pump, args=(adapter.stdout, writer), daemon=True).start()
elif argv[:2] == ["acp", "server"]:
    record(role="client", argv=argv)
    conn = socket.socket(socket.AF_UNIX)
    conn.connect(argv[argv.index("--endpoint") + 1])
    threading.Thread(target=pump, args=(sys.stdin.buffer, conn.makefile("wb")), daemon=True).start()
    pump(conn.makefile("rb"), sys.stdout.buffer)
else:
    sys.exit(f"fake ah: unexpected {{argv}}")
"""


class RunShWorld:
    """brain/run.sh --ah-acp-server with stand-ins on PATH for `uv`, `ah` and
    `claude-code-acp`. `uv_behaviour` is the stand-in brain's: "brain" (run
    the real brain.py) or "exit 3"; `ah_listens` whether the stand-in access
    point binds its socket or exits at once."""

    def __init__(self, tmp_path, uv_behaviour="brain", ah_listens=True):
        self.tmp = tmp_path
        self.bin_dir = tmp_path / "bin"
        self.bin_dir.mkdir()
        self.ah_record = tmp_path / "ah.jsonl"
        self.uv_record = tmp_path / "uv.json"
        self.port_file = tmp_path / "port"
        self.log_path = tmp_path / "run.log"
        (tmp_path / "workspace").mkdir()
        executable(self.bin_dir / "claude-code-acp", "#!/bin/sh\nexit 0\n")
        self.ah = executable(self.bin_dir / "ah", f"#!{sys.executable}\n" + FAKE_AH.format(
            record=str(self.ah_record), keys=TELEMETRY_KEYS, listen=ah_listens))
        end = {"brain": 'os.execv(sys.executable, [sys.executable] + argv[3:])', "exit 3": "sys.exit(3)"}[uv_behaviour]
        executable(self.bin_dir / "uv", f"""#!{sys.executable}
import json, os, sys
argv = sys.argv[1:]
json.dump({{"argv": argv, "pid": os.getpid()}}, open({str(self.uv_record)!r}, "w"))
{end}
""")
        # A short TMPDIR: the server's socket path must fit a Unix socket
        # address (104 bytes on macOS), which pytest's tmp_path may not.
        self.short_tmp = tempfile.mkdtemp(prefix="bac", dir="/tmp")
        # AH_ACP_ACCOUNT is not inherited: a caller's pin would change the
        # access point's argv; the pin's own test sets it.
        env = {k: v for k, v in os.environ.items() if k not in TELEMETRY_KEYS and k != "AH_ACP_ACCOUNT"}
        # AH_BIN and AH_ACP_ADAPTER are set, never inherited: a caller's
        # exported AH_BIN would otherwise run the real ah.
        self.adapter = f"{sys.executable} {FAKE_AGENT}"
        self.env = dict(env, PATH=f"{self.bin_dir}:{os.environ['PATH']}", AH_BIN=str(self.ah),
                        AH_ACP_ADAPTER=self.adapter, VOICE_POC_SHELL="voice-mode", HOME=str(tmp_path),
                        TMPDIR=self.short_tmp, PYTHONDONTWRITEBYTECODE="1",
                        FAKE_ACP_LOG=str(tmp_path / "agent.jsonl"))
        self.argv = ["bash", str(RUN_SH), "--ah-acp-server", "--responder", "none", "--trace", "--port", "0",
                     "--port-file", str(self.port_file), "--cwd", str(tmp_path / "workspace")]
        self.proc = None
        # Set once assert_nothing_left has seen every recorded process gone:
        # their pids are then no longer this test's and may be reused, so
        # close() must not signal them.
        self.all_gone = False

    @staticmethod
    def _default_sigint():
        # A shell cannot trap a signal it was started with ignored (bash
        # manual, "Signals"), and a test run started as a background job
        # inherits SIGINT ignored. run.sh's SIGINT handling is under test, so
        # it starts with the default disposition.
        signal.signal(signal.SIGINT, signal.SIG_DFL)

    def run(self):
        with open(self.log_path, "w") as log:
            return subprocess.run(self.argv, env=self.env, stdout=log, stderr=subprocess.STDOUT, timeout=60,
                                  preexec_fn=self._default_sigint)

    def start(self):
        """Start run.sh and wait until the brain serves (its warm-up done)."""
        with open(self.log_path, "w") as log:
            self.proc = subprocess.Popen(self.argv, env=self.env, stdout=log, stderr=subprocess.STDOUT,
                                         preexec_fn=self._default_sigint)
        deadline = time.time() + 60
        while not self.port_file.exists():
            assert self.proc.poll() is None, f"run.sh exited {self.proc.returncode}: {self.log()}"
            assert time.time() < deadline, f"the brain never served: {self.log()}"
            time.sleep(0.05)
        self.url = f"http://127.0.0.1:{self.port_file.read_text().strip()}"
        return self.proc

    def log(self):
        return self.log_path.read_text() if self.log_path.exists() else ""

    def ah_records(self, role):
        if not self.ah_record.exists():
            return []
        return [r for r in map(json.loads, self.ah_record.read_text().splitlines()) if r["role"] == role]

    def receiver(self):
        """The brain's OpenTelemetry receiver, from its log (brain.py --trace)."""
        line = next(line for line in self.log().splitlines() if "telemetry receiver on " in line)
        return line.split("telemetry receiver on ", 1)[1].strip()

    def ask(self, rid, text="Which branch is the platform repo on?"):
        """One question over /v1/brain/events, then its trace entry."""
        body = {"id": rid, "events": [{"type": "conversation_start"}, {"type": "user", "text": text}]}
        req = urllib.request.Request(self.url + "/v1/brain/events", data=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=30) as r:
            json.loads(r.read())
        with urllib.request.urlopen(f"{self.url}/v1/brain/trace?id={rid}", timeout=30) as r:
            return json.loads(r.read())["requests"][0]

    def pids(self):
        """Every process of the route: the brain, its agent script (the
        parent of the access point and the relay), the access point, the
        relay and the adapters."""
        pids = set()
        if self.uv_record.exists():
            pids.add(json.loads(self.uv_record.read_text())["pid"])
        for r in self.ah_records("access-point") + self.ah_records("client"):
            pids.update((r["pid"], r["ppid"]))
        pids.update(r["adapter_pid"] for r in self.ah_records("adapter"))
        return pids

    def assert_nothing_left(self):
        """Every process of the route is gone, and the socket directory is
        removed."""
        pids = self.pids()
        assert pids, "something was started"
        deadline = time.time() + 15
        for pid in pids:
            while True:
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
                if time.time() > deadline:
                    os.kill(pid, signal.SIGKILL)  # a pid this test's stand-ins started
                    pytest.fail(f"process {pid} outlived the brain")
                time.sleep(0.1)
        self.all_gone = True
        while os.listdir(self.short_tmp) and time.time() < deadline:
            time.sleep(0.1)
        assert os.listdir(self.short_tmp) == [], "the access point's socket directory is removed"

    def close(self):
        if self.proc is not None and self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()
        # A test that failed before its processes were seen to end: kill
        # the ones its stand-ins started and recorded.
        for pid in [] if self.all_gone else self.pids():
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        shutil.rmtree(self.short_tmp, ignore_errors=True)


def stop(world, sig=signal.SIGTERM):
    world.proc.send_signal(sig)
    world.proc.wait(timeout=30)
    return world.proc.returncode


def test_run_sh_routes_the_brain_through_the_ah_acp_server(tmp_path):
    world = RunShWorld(tmp_path)
    try:
        world.start()
        uv = json.loads(world.uv_record.read_text())
        assert "--ah-acp-server" not in uv["argv"], "run.sh's own flag is not brain.py's"
        assert uv["argv"][:7] == ["run", "--quiet", "python", "brain.py", "--responder", "none", "--trace"]
        assert uv["argv"][-2] == "--agent-command"
        # brain.py splits it with shlex (brain.py main).
        assert shlex.split(uv["argv"][-1]) == [str(AGENT_SH), str(world.ah), world.adapter]

        [server] = world.ah_records("access-point")
        socket_path = server["argv"][server["argv"].index("--acp-uds") + 1]
        assert server["argv"] == ["agent", "access-point", "--acp-uds", socket_path,
                                  "--acp-standard-agents", "false", "--fs-snapshots", "disable",
                                  "--acp-agent-cmd", world.adapter]
        [client] = world.ah_records("client")
        assert client["argv"] == ["acp", "server", "--endpoint", socket_path, "--daemonize", "disabled"], \
            "no daemon may be spawned"
        assert client["ppid"] == server["ppid"], "the agent script runs both"
        assert world.ah_records("adapter"), "the brain's session reached an adapter"
        assert stop(world) == 143
        world.assert_nothing_left()
    finally:
        world.close()


def test_ah_acp_account_pins_the_access_point_to_one_account(tmp_path):
    """AH_ACP_ACCOUNT reaches the access point as `--account <value>`, and only
    when it is set and not empty (agent-harbor specs/ACP.md, "An operator's
    account pin"). The value is an invented name."""
    for name, value, expected in [("set", "claude:pinned-test-account", ["--account", "claude:pinned-test-account"]),
                                  ("empty", "", [])]:
        (tmp_path / name).mkdir()
        world = RunShWorld(tmp_path / name)
        world.env["AH_ACP_ACCOUNT"] = value
        try:
            world.start()
            [server] = world.ah_records("access-point")
            socket_path = server["argv"][server["argv"].index("--acp-uds") + 1]
            assert server["argv"] == ["agent", "access-point", "--acp-uds", socket_path,
                                      "--acp-standard-agents", "false", "--fs-snapshots", "disable",
                                      "--acp-agent-cmd", world.adapter] + expected
            assert world.ah_records("adapter"), "the brain's session reached an adapter"
            assert stop(world) == 143
            world.assert_nothing_left()
        finally:
            world.close()


def test_the_access_point_gives_its_adapter_the_brains_telemetry(tmp_path):
    """The defect of 2026-11-14: the adapter the access point spawns must get
    the brain's telemetry variables, and the answering turn its model
    telemetry."""
    world = RunShWorld(tmp_path)
    try:
        world.start()
        expected = telemetry.claude_code_env(world.receiver())
        for adapter in world.ah_records("adapter"):
            assert adapter["env"] == expected, "the adapter has the brain's telemetry environment"
        entry = world.ask("telemetry-1")
        assert [r["name"] for r in entry["telemetry"]] == ["api_request"], world.log()
        assert entry["breakdown"]["model_secs"] is not None, "the answering turn has model telemetry"
        assert stop(world) == 143
        world.assert_nothing_left()
    finally:
        world.close()


def test_two_brains_get_their_own_access_points_and_telemetry(tmp_path):
    worlds = []
    for name in ("a", "b"):
        (tmp_path / name).mkdir()
        worlds.append(RunShWorld(tmp_path / name))
    try:
        for world in worlds:
            world.start()
        sockets = set()
        for i, world in enumerate(worlds):
            [server] = world.ah_records("access-point")
            sockets.add(server["argv"][server["argv"].index("--acp-uds") + 1])
            [adapter] = world.ah_records("adapter")
            assert adapter["env"]["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT"] == world.receiver()
            assert world.ask(f"brain-{i}")["breakdown"]["model_secs"] is not None
        assert len(sockets) == 2, "no access point is shared"
        assert worlds[0].receiver() != worlds[1].receiver()
        for world in worlds:
            assert stop(world) == 143
            world.assert_nothing_left()
    finally:
        for world in worlds:
            world.close()


@pytest.mark.parametrize("sig, status", [(signal.SIGTERM, 143), (signal.SIGINT, 130)])
def test_run_sh_stops_the_access_point_and_the_brain_when_it_is_stopped(tmp_path, sig, status):
    world = RunShWorld(tmp_path)
    try:
        world.start()
        assert stop(world, sig) == status
        world.assert_nothing_left()
    finally:
        world.close()


def test_the_access_point_ends_when_the_brain_is_killed(tmp_path):
    """brain.py killed outright cannot stop its agent, and the relay does not
    end when its input closes: the agent script notices it is no longer the
    brain's child."""
    world = RunShWorld(tmp_path)
    try:
        world.start()
        os.kill(json.loads(world.uv_record.read_text())["pid"], signal.SIGKILL)  # the stand-in uv's pid
        world.proc.wait(timeout=30)
        assert world.proc.returncode == 128 + signal.SIGKILL, "run.sh exits with the brain's status"
        world.assert_nothing_left()
    finally:
        world.close()


def test_run_sh_exits_with_a_failing_brains_status(tmp_path):
    world = RunShWorld(tmp_path, uv_behaviour="exit 3")
    try:
        done = world.run()
        assert done.returncode == 3, "run.sh exits with the brain's status"
        assert world.ah_records("access-point") == [], "only the brain starts the access point"
        world.assert_nothing_left()
    finally:
        world.close()


def test_the_brain_fails_at_once_when_the_server_does_not_listen(tmp_path):
    world = RunShWorld(tmp_path, ah_listens=False)
    try:
        started = time.time()
        done = world.run()
        assert done.returncode == 1, world.log()
        assert time.time() - started < 30, "the brain does not wait out its request timeout"
        assert "exited before listening" in world.log()
        assert "initialize: the agent process exited" in world.log()
        assert not world.port_file.exists(), "the brain never served"
        world.assert_nothing_left()
    finally:
        world.close()
