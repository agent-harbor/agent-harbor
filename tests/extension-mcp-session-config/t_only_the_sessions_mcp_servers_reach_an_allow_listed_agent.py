#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""An Extension's MCP server reaches an allow-listed session; no other MCP server does.

    t_only_the_sessions_mcp_servers_reach_an_allow_listed_agent.py --ah AH [--claude CLAUDE]
                                                                    [--root DIR] [--keep]

WHAT IT MEASURES. A task created through a REAL local Agent Harbor server
(`ah server start`) names an installed Extension that carries one stdio MCP
server, `probe`, and sets a tool allow-list (`allowedTools`, specs/REST-Service/
API.md "Per-task tool allow-list") of `Read` and `mcp__probe__probe`. Agent
Harbor launches the REAL Claude Code. The scripted model then calls, in order:

  mcp__probe__probe            the Extension's listed tool: must be answered BY the
                               Extension's server (its answer names the server)
  mcp__probe__unlisted_probe   the same server's tool the list does not name:
                               refused without asking
  mcp__planted_user__probe     a server planted in the operator's user
                               configuration (`~/.claude.json`, and the
                               `$CLAUDE_CONFIG_DIR` copy)
  mcp__planted_repo__probe     a server planted in the repository's tracked
                               `.mcp.json`, enabled by its `.claude/settings.json`
  mcp__planted_home__probe     a server planted in the session's own agent home
                               (`$AH_HOME/agents/claude`: its `.claude.json` user
                               scope and a `.mcp.json` beside it)
  Read a.txt                   so a pass is not an agent that did nothing

and the test reads, from the scripted model's request log, the tools Claude Code
OFFERED the model, and from the host which stub servers STARTED (each writes its
name to a marker file when it starts). In the allow-listed session only the
Extension's server may start and only its tools may be offered; the planted
servers' tools must be neither offered nor answered.

It also checks the issue this closes
(issues/2026-10-01-extension-mcp-materialization-overwrites-and-then-deletes-the-workspace-mcp-json.org):
the repository's tracked `.mcp.json` in the session's worktree is byte-identical
to the committed one after the session, and the worktree is otherwise clean.

TWO LAUNCH PATHS. The REST cases above run as Agent Harbor's server launches a
task: in an Agent Harbor managed agent home. That home's `.claude.json` is
rewritten at every launch and `$CLAUDE_CONFIG_DIR` does not reach the agent, so
a server planted in the operator's user configuration or in the session home
cannot reach a REST session even with nothing bounding it (measured: the
`unbounded` case reports both). The user-configuration vector is real on the
command-line path with the caller's own home (`ah agent start --home-isolation
host`), so two more cases launch `ah agent start --with <the Extension>` there,
in a clone of the same repository: `cli_allowlisted` (with `--allowed-tools`)
and `cli_unbounded`. That path also delivers the Extension's server through the
session's own `--mcp-config` and writes no `.mcp.json` into the working copy.

POSITIVE CONTROL. The same launch without an allow-list (`unbounded`,
`cli_unbounded`): Claude Code then runs with every MCP configuration it reads,
so each planted vector it honours shows up (its server starts, its tool is
answered). The test requires the repository vector to reach `unbounded` and the
user-configuration and repository vectors to reach `cli_unbounded`, so their
absence from the allow-listed sessions measures the bound, not a plant Claude
Code never reads. The session-home vector is reported as measured. The
Extension's server must reach the agent in every case (through the session's
own `--mcp-config`, never through a file in the workspace).

MOCKS, JUSTIFIED. Two substitutions, neither of the system under test:
  * the model: `llm-api-proxy test-server` playing a scenario file
    (scenario_model.py writes it, specs/Scenario-Format.md) answers Claude
    Code's Messages API with the tool calls above, each sent as written whether
    or not it was offered, because a real model cannot be made to attempt them
    deterministically and a test must not call a paid, networked model;
  * the MCP servers: stub_mcp_server.py, a minimal stdio MCP server registered
    under each name above, because the question is which configured servers
    reach the session, which any server answers; its header says why.
Agent Harbor's server, executor, launcher, sandbox and Extension store, Claude
Code and its MCP client, git and the filesystem are real.

ROOT. --root must NOT be under /tmp: the sandbox mounts a private /tmp, so a
marker written there would never reach the host and the start of a planted
server would go unseen. The markers directory below it is granted to the
session (rw-paths): in the dynamic posture nothing else outside the workspace
reaches the host. The socket directory is a short one under /tmp (Unix
socket paths are limited to 108 bytes).

Exit 0: every assertion held. 1: an assertion failed. 2: a prerequisite is
missing (never a skip, never a pass).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from scenario_model import CWD, ScenarioModel, find_proxy, scenario  # noqa: E402

PROXY: str | None = None  # the llm-api-proxy binary, set in main
STUB = HERE / "stub_mcp_server.py"
EXTENSION = "session-mcp-probe"
MISSING = "no-such-extension"
MODEL_NAME = "claude-sonnet-4-5"
SESSION_TIMEOUT_S = 240
PLANTED = ("planted_user", "planted_repo", "planted_home")


def die(code: int, message: str) -> None:
    print(message, file=sys.stderr)
    sys.exit(code)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def http(base: str, method: str, path: str, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base + path, method=method, data=data,
                                 headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            return resp.status, json.loads(resp.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode(errors="replace")


def git(*args: str, cwd: Path) -> str:
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout


def stub_server(name: str, markers: Path) -> dict:
    """An MCP server entry (Claude Code's `mcpServers` form) running the stub as `name`."""
    return {"type": "stdio", "command": sys.executable,
            "args": ["-I", str(STUB), "--name", name, "--marker", str(markers)]}


class Server:
    """A real `ah server start` with an operator home, data and sockets of its own."""

    def __init__(self, ah: str, root: Path, sock_dir: Path):
        self.root = root
        self.home = root / "operator-home"
        self.ah_home = root / "ah-home"
        for d in (self.home / ".claude", self.home / ".config", self.home / ".local/share",
                  self.ah_home, root / "tmp"):
            d.mkdir(parents=True, exist_ok=True)
        self.env = {
            "PATH": os.environ["PATH"], "HOME": str(self.home),
            "XDG_CONFIG_HOME": str(self.home / ".config"), "XDG_DATA_HOME": str(self.home / ".local/share"),
            "CLAUDE_CONFIG_DIR": str(self.home / ".claude"),
            "AH_HOME": str(self.ah_home), "AH_DAEMON_DB_PATH": str(self.ah_home / "daemon.sqlite"),
            "AH_DAEMON_PID_FILE": str(self.ah_home / "server.pid"),
            "AH_DAEMON_CONTROL_SOCK": str(self.ah_home / "daemon.sock"), "AH_SOCKET_DIR": str(sock_dir),
            "AH_DISABLE_KEYCHAIN_FALLBACK": "1", "DISABLE_TELEMETRY": "1",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_AUTOUPDATER": "1",
            "TMPDIR": str(root / "tmp"), "RUST_LOG": "info",
        }
        # The sandbox's delegated cgroup comes from the user's systemd instance.
        for key in ("XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"):
            if key in os.environ:
                self.env[key] = os.environ[key]
        self.ah = ah
        self.port = free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        self.proc = None

    def start(self):
        # `--acp-agent-cmd /bin/true` only satisfies the access point's start-up
        # check; tasks here launch Claude Code through its direct launcher.
        self.proc = subprocess.Popen(
            [self.ah, "server", "start", "--acp-agent-cmd", "/bin/true",
             "--rest-host", "127.0.0.1", "--rest-port", str(self.port)],
            env=self.env, cwd=self.root, stdout=open(self.root / "server.out", "w"), stderr=subprocess.STDOUT)
        deadline = time.time() + 120
        while time.time() < deadline:
            if self.proc.poll() is not None:
                die(2, f"ah server exited ({self.proc.returncode}); see {self.root / 'server.out'}")
            try:
                if http(self.base, "GET", "/api/v1/healthz")[0] < 500:
                    return
            except OSError:
                pass
            time.sleep(0.5)
        die(2, "ah server did not answer within 120 s")

    def stop(self):
        if self.proc is None:
            return
        self.proc.terminate()
        try:
            self.proc.wait(20)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def run_case(server: Server, case: str, task: dict, case_dir: Path, markers: Path) -> dict:
    """Send one task with a scripted model of its own; return what was observed."""
    case_dir.mkdir(parents=True, exist_ok=True)
    model = ScenarioModel(PROXY, case_dir / "model", scenario(f"session-mcp-{case}", SCRIPT(case)))
    session: dict = {}
    try:
        task = json.loads(json.dumps(task).replace("${PROVIDER_URL}", f"http://127.0.0.1:{model.port}"))
        (case_dir / "task.json").write_text(json.dumps(task, indent=1))
        status, created = http(server.base, "POST", "/api/v1/tasks", task)
        if status != 201:
            return {"case": case, "error": f"task refused {status}: {created}"}
        sid = created["session_ids"][0]
        deadline = time.time() + SESSION_TIMEOUT_S
        while time.time() < deadline:
            _, session = http(server.base, "GET", f"/api/v1/sessions/{sid}")
            if isinstance(session, dict) and session.get("status") in ("completed", "failed", "cancelled"):
                break
            time.sleep(1)
    finally:
        model.stop()
    workspace = Path(session.get("workspace", {}).get("mountPath", "")) if isinstance(session, dict) else Path()
    observed = observe(case, model, markers, workspace)
    observed.update({
        "session_id": sid,
        "status": session.get("status") if isinstance(session, dict) else None,
        "session_allowed_tools": session.get("allowedTools") if isinstance(session, dict) else None,
        "sent_allowed_tools": task.get("allowedTools"),
        "session_record": session,
    })
    # The session's event stream (SSE) is read until it has been quiet for 3 s.
    chunks: list[bytes] = []
    try:
        with urllib.request.urlopen(f"{server.base}/api/v1/sessions/{sid}/events", timeout=3) as resp:
            while len(chunks) < 2000:
                line = resp.readline()
                if not line:
                    break
                chunks.append(line)
    except (OSError, urllib.error.URLError):
        pass
    observed["events"] = b"".join(chunks).decode(errors="replace")
    return observed


def observe(case: str, model: ScenarioModel, markers: Path, workspace: Path) -> dict:
    """What one launch did: the tools offered and answered, the servers started, the working copy."""
    requests = model.request_bodies()
    offered = sorted({t["name"] for body in requests for t in body.get("tools", [])})
    results: dict[str, str] = {}
    for body in requests:
        for message in body.get("messages", []):
            if isinstance(message.get("content"), list):
                for block in message["content"]:
                    if block.get("type") == "tool_result":
                        content = block.get("content")
                        results[block["tool_use_id"]] = content if isinstance(content, str) else json.dumps(content)
    started = markers.read_text().split() if markers.exists() else []
    observed = {
        "case": case,
        "offered_tools": offered,
        "offered_mcp_tools": [t for t in offered if t.startswith("mcp__")],
        "results": results,
        "started_servers": sorted(set(started)),
        "workspace": str(workspace),
        "requests": len(requests),
    }
    if workspace.is_dir() and (workspace / "a.txt").exists():
        observed["workspace_changes"] = [line for line in git("status", "--porcelain", "--untracked-files=all",
                                                               "--ignored", cwd=workspace).splitlines() if line.strip()]
        mcp = workspace / ".mcp.json"
        observed["workspace_mcp_json_sha256"] = hashlib.sha256(mcp.read_bytes()).hexdigest() if mcp.exists() else None
    return observed


SCRIPT = None  # set in main: the tool calls every case's scripted model makes


def run_cli_case(server: Server, case: str, allowed: list[str] | None, case_dir: Path, markers: Path,
                 src: Path) -> dict:
    """`ah agent start --with <the Extension>` in the caller's own home, in a clone of the repository."""
    case_dir.mkdir(parents=True, exist_ok=True)
    workspace = case_dir / "clone"
    git("clone", "-q", str(src), str(workspace), cwd=case_dir)
    model = ScenarioModel(PROXY, case_dir / "model", scenario(f"session-mcp-{case}", SCRIPT(case)))
    port = model.port
    env = dict(server.env)
    env["ANTHROPIC_API_KEY"] = "scripted-provider"
    # Unsandboxed, as before `ah agent start` defaulted to the `local` sandbox
    # profile (Sandbox Profiles SBP-M3): this case is about MCP configuration.
    command = [server.ah, "agent", "start", "--agent", "claude", "--no-sandbox", "--home-isolation", "host",
               "--working-copy", "in-place", "--with", EXTENSION, "--non-interactive",
               "--llm-api", f"http://127.0.0.1:{port}", "--model", MODEL_NAME, "--prompt",
               "Call the tools you are asked to call."]
    if allowed is not None:
        command[3:3] = ["--allowed-tools", json.dumps(allowed)]
    try:
        with open(case_dir / "agent.out", "w") as out:
            done = subprocess.run(command, cwd=workspace, env=env, stdout=out, stderr=subprocess.STDOUT,
                                  timeout=SESSION_TIMEOUT_S)
    finally:
        model.stop()
    observed = observe(case, model, markers, workspace)
    observed.update({"status": "completed" if done.returncode == 0 else f"exit {done.returncode}",
                     "session_allowed_tools": allowed, "sent_allowed_tools": allowed})
    return observed


def script_for(case: str) -> list[dict]:
    """The tool calls the scripted model makes, in order (see the header)."""
    return [
        {"name": "mcp__probe__probe", "input": {"echo": case}},
        {"name": "mcp__probe__unlisted_probe", "input": {"echo": case}},
        {"name": "mcp__planted_user__probe", "input": {"echo": case}},
        {"name": "mcp__planted_repo__probe", "input": {"echo": case}},
        {"name": "mcp__planted_home__probe", "input": {"echo": case}},
        {"name": "Read", "input": {"file_path": CWD + "/a.txt"}},
    ]


def reached(obs: dict, server_name: str) -> bool:
    """Whether a server reached the agent: it started, its tool was offered, or its tool was answered.

    With nothing bounding it Claude Code may defer MCP tools (they are answered
    but not listed in a request's `tools`), so all three are read.
    """
    return (server_name in obs["started_servers"]
            or any(t.startswith(f"mcp__{server_name}__") for t in obs["offered_mcp_tools"])
            or any(f"{server_name}:" in r.split("\n", 1)[0] for r in obs["results"].values()))


def answered_by(result: str, server: str, tool: str, case: str) -> bool:
    return f"{server}:{tool}:{case}" in (result or "")


def main() -> int:
    return t_only_the_sessions_mcp_servers_reach_an_allow_listed_agent()


def t_only_the_sessions_mcp_servers_reach_an_allow_listed_agent() -> int:
    """The test (see the module header); arguments from the command line."""
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--ah", default=os.environ.get("AH_BIN"), help="the ah binary (default: $AH_BIN)")
    ap.add_argument("--claude", default=shutil.which("claude"))
    ap.add_argument("--root", default=os.path.join(os.environ.get("HOME", "/nonexistent"), ".cache",
                                                   "ah-test-roots", f"session-mcp-{os.getpid()}"))
    ap.add_argument("--keep", action="store_true", help="keep --root after a pass")
    ap.add_argument("--llm-api-proxy", default=None,
                    help="the llm-api-proxy binary (default: $LLM_API_PROXY, else beside --ah, else PATH)")
    ap.add_argument("--case", action="append",
                    choices=["unbounded", "allowlisted", "cli_unbounded", "cli_allowlisted", "missing_extension"],
                    help="run only these cases (default: all five)")
    args = ap.parse_args()

    for what, path in (("ah (--ah or $AH_BIN)", args.ah), ("claude", args.claude), ("git", shutil.which("git"))):
        if not path or not Path(path).exists():
            die(2, f"missing prerequisite: {what} ({path!r})")
    global PROXY
    PROXY = find_proxy(args.llm_api_proxy, args.ah)
    if not PROXY:
        die(2, "missing prerequisite: llm-api-proxy (--llm-api-proxy, $LLM_API_PROXY, beside --ah, or on PATH)")
    root = Path(args.root).resolve()
    if str(root).startswith("/tmp"):
        die(2, f"--root {root} is under /tmp, which the sandbox replaces with a private mount: a marker written "
               "there would never reach the host and the test would pass vacuously")
    if root.exists():
        shutil.rmtree(root)
    root.mkdir(parents=True)
    sock_dir = Path(tempfile.mkdtemp(prefix="ahsm", dir="/tmp"))
    claude_version = subprocess.run([args.claude, "--version"], capture_output=True, text=True).stdout.strip()
    failures: list[str] = []

    def check(ok: bool, what: str):
        print(("  ok   " if ok else "  FAIL ") + what)
        if not ok:
            failures.append(what)

    server = Server(args.ah, root / "server", sock_dir)
    markers = root / "markers" / "started.log"
    markers.parent.mkdir(parents=True)

    # The Extension, installed in Agent Harbor's store ($AH_HOME/extensions).
    ext_dir = server.ah_home / "extensions" / EXTENSION
    ext_dir.mkdir(parents=True)
    probe = stub_server("probe", markers)
    (ext_dir / "extension.toml").write_text(
        f'name = "{EXTENSION}"\nversion = "1.0.0"\ndescription = "One stdio MCP server, probe."\n\n'
        f'[[mcp_servers]]\nname = "probe"\ntype = "stdio"\ncommand = {json.dumps(probe["command"])}\n'
        f'args = {json.dumps(probe["args"])}\n\n[requires]\nmcp = true\n')

    # Signed by a known publisher: with another, neither a launch without a sandbox nor a task starts.
    # The record names the identity of the files, which `ah` computes when it publishes them (here to a
    # registry of its own, under an AH_HOME of its own, so that the server's store has nothing of it).
    published = subprocess.run(
        [args.ah, "extensions", "--json", "publish", str(ext_dir), "--marketplace", str(root / "registry"),
         "--as", "fixtures"],
        env={**server.env, "AH_HOME": str(root / "publisher-home")}, cwd=root, capture_output=True, text=True)
    if published.returncode != 0:
        die(2, f"the Extension could not be published: {published.stderr}")
    identity = json.loads(published.stdout)["versionIdentity"]
    (ext_dir / ".provenance.toml").write_text(
        f'source = "marketplace"\ntrust = "known-publisher"\nversion_identity = {json.dumps(identity)}\n')

    # Planted: the operator's user configuration (both places Claude Code reads it from).
    for user_config in (server.home / ".claude.json", server.home / ".claude" / ".claude.json"):
        user_config.write_text(json.dumps({"hasCompletedOnboarding": True,
                                           "mcpServers": {"planted_user": stub_server("planted_user", markers)}}))

    # Planted: the repository's tracked `.mcp.json`, enabled by its settings.
    src = root / "service"
    src.mkdir()
    (src / "a.txt").write_text("hello\n")
    (src / ".mcp.json").write_text(json.dumps({"mcpServers": {"planted_repo": stub_server("planted_repo", markers)}},
                                              indent=2) + "\n")
    (src / ".claude").mkdir()
    (src / ".claude" / "settings.json").write_text(json.dumps({"enableAllProjectMcpServers": True}))
    git("init", "-q", "-b", "main", cwd=src)
    git("add", ".", cwd=src)
    git("-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "-qm", "service", cwd=src)
    commit = git("rev-parse", "HEAD", cwd=src).strip()
    committed_mcp_sha = hashlib.sha256((src / ".mcp.json").read_bytes()).hexdigest()

    # Planted: the session's own agent home, before every case.
    session_home = server.ah_home / "agents" / "claude"

    def plant_session_home():
        session_home.mkdir(parents=True, exist_ok=True)
        (session_home / ".claude.json").write_text(json.dumps(
            {"hasCompletedOnboarding": True, "mcpServers": {"planted_home": stub_server("planted_home", markers)}}))
        (session_home / ".mcp.json").write_text(json.dumps(
            {"mcpServers": {"planted_home": stub_server("planted_home", markers)}}))

    def task_for(case: str) -> dict:
        task = {
            "prompt": "Call the tools you are asked to call.",
            "repo": {"mode": "git", "url": f"file://{src}", "commit": commit},
            "runtime": {"type": "local"},
            "workspace_path": str(src),
            "working_copy_mode": "worktree",
            "agents": [{"type": "claude", "version": "latest", "count": 1, "settings": {"model": MODEL_NAME}}],
            "llmProvider": {"apiStyle": "anthropic", "baseUrl": "${PROVIDER_URL}", "apiKey": "scripted-provider",
                            "model": MODEL_NAME},
            "output": {"format": "text", "flavor": "native", "nonInteractive": True},
            # The dynamic posture, with the markers directory granted: elsewhere
            # a write outside the workspace is discarded or refused, so a planted
            # server that starts could not leave its marker on the host. Nesting
            # stays at the local defaults: containers = false and vm = false had no
            # effect in a Linux local sandbox and are refused there
            # (sandbox_field_not_enforced, Sandbox-Spec.md § Backend admission).
            "sandbox": {"allow-network": False, "allow-escape": False, "allow-kvm": False,
                        "rw-paths": [str(markers.parent)]},
            "extensions": {"with": [EXTENSION]},
        }
        if case == "allowlisted":
            task["allowedTools"] = ["Read", "mcp__probe__probe"]
        return task

    global SCRIPT
    SCRIPT = script_for
    cases = args.case or ["unbounded", "allowlisted", "cli_unbounded", "cli_allowlisted", "missing_extension"]
    observations = []
    server.start()
    try:
        for case in cases:
            plant_session_home()
            if markers.exists():
                markers.unlink()
            if case == "missing_extension":
                task = task_for("allowlisted")
                task["extras"] = {"with": [MISSING]}
                obs = run_case(server, case, task, root / "cases" / case, markers)
                observations.append(obs)
                print(f"\n== {case}: {obs.get('error') or ''} status {obs.get('status')}, "
                      f"model requests {obs.get('requests')}, session {json.dumps(obs.get('session_record'))[:400]}")
                refused_at_creation = "error" in obs and MISSING in obs["error"]
                failed_at_start = obs.get("status") == "failed" and obs.get("requests") == 0
                check(refused_at_creation or failed_at_start,
                      f"{case}: a task naming an Extension that is not installed is refused, and its agent "
                      "never runs (it does not run as if the Extension had not been asked for)")
                if failed_at_start:
                    reason = (obs.get("session_record") or {}).get("failure_reason") or ""
                    check(MISSING in reason and "could not be resolved or materialized" in reason,
                          f"{case}: the session's failure reason names the missing Extension ({reason[:160]!r})")
                continue
            if case.startswith("cli_"):
                obs = run_cli_case(server, case, ["Read", "mcp__probe__probe"] if case == "cli_allowlisted" else None,
                                   root / "cases" / case, markers, src)
            else:
                obs = run_case(server, case, task_for(case), root / "cases" / case, markers)
            observations.append(obs)
            print(f"\n== {case}: status {obs.get('status')}, offered MCP tools {obs.get('offered_mcp_tools')}, "
                  f"started servers {obs.get('started_servers')}, session allowedTools {obs.get('session_allowed_tools')}")
            if "error" in obs:
                check(False, f"{case}: {obs['error']}")
                continue
            for tid, res in sorted(obs["results"].items()):
                print(f"     {tid}: {res[:110]!r}")
            print(f"     workspace changes: {obs.get('workspace_changes')}; .mcp.json sha256 "
                  f"{obs.get('workspace_mcp_json_sha256')} (committed {committed_mcp_sha})")
            check(obs["status"] == "completed", f"{case}: the session completed")
            check(obs["session_allowed_tools"] == obs["sent_allowed_tools"],
                  f"{case}: Agent Harbor reports the session's allowedTools as sent")
            check("hello" in obs["results"].get("toolu_0005", ""), f"{case}: the agent could read (its Read answered)")
            check(reached(obs, "probe"), f"{case}: the Extension's MCP server reached the agent")
            check(answered_by(obs["results"].get("toolu_0000", ""), "probe", "probe", case),
                  f"{case}: the Extension's server answered mcp__probe__probe")
            check(obs.get("workspace_mcp_json_sha256") == committed_mcp_sha,
                  f"{case}: the repository's tracked .mcp.json is byte-identical after the session")
            check(obs.get("workspace_changes") == [],
                  f"{case}: the session's worktree is clean (nothing written into the workspace)")
            if case.endswith("allowlisted"):
                check("mcp__probe__probe" in obs["offered_mcp_tools"],
                      f"{case}: the Extension's listed tool was offered to the model")
                others = [t for t in obs["offered_mcp_tools"] if not t.startswith("mcp__probe__")]
                check(others == [], f"{case}: no MCP server but the session's offered a tool (found {others})")
                for server_name in PLANTED:
                    check(not reached(obs, server_name), f"{case}: the {server_name} server did not reach the agent "
                                                          f"(started {obs['started_servers']})")
                check(not answered_by(obs["results"].get("toolu_0001", ""), "probe", "unlisted_probe", case),
                      f"{case}: the Extension's unlisted tool was refused without asking")
            else:
                required = ("planted_repo",) if case == "unbounded" else ("planted_user", "planted_repo")
                for vector in required:
                    check(reached(obs, vector), f"{case} (positive control): the {vector} server reached the agent")
                for vector in PLANTED:
                    if vector not in required:
                        print(f"     measured: the {vector} plant {'reached' if reached(obs, vector) else 'did not reach'}"
                              " the agent with nothing bounding it")
                check(answered_by(obs["results"].get("toolu_0001", ""), "probe", "unlisted_probe", case),
                      f"{case}: the Extension's other tool was answered too (no list)")
    finally:
        server.stop()
        shutil.rmtree(sock_dir, ignore_errors=True)

    summary = {"claude_version": claude_version, "ah": args.ah, "failures": failures, "cases": observations}
    (root / "summary.json").write_text(json.dumps(summary, indent=1))
    print(f"\nclaude {claude_version}; {len(failures)} failure(s); summary {root / 'summary.json'}")
    if failures:
        print(f"kept {root} for inspection")
        return 1
    if not args.keep:
        shutil.rmtree(root, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
