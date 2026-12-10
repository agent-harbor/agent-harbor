#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""ICH1 D7: a real Codex session hands a password prompt to a person, end to end.

`specs/Agent-Anti-Halting.md` AAH-AREQ5 ("Observed"); milestone ICH1 of
`milestones/2026-12-04-Interactive-Command-Handover.milestones.org`.

Why a script and not a test: the run needs a real model, which on a fleet host
is reached through the host's remote LLM proxy, and under a test run (`NEXTEST`,
`AH_TEST_HARNESS` or `AH_TEST_SUITE_RUN_ID`) Agent Harbor refuses every server
that is not on this host (`ah_rest_client::test_isolation::off_host_refusal`).
Issue #724 proposes a narrow opt-in; until it lands, the in-tree test
`crates/ah-cli/tests/real_agent_sudo_handover.rs` cannot run, and this script is
the run. It refuses to start under a test run.

What it does, all with this build's `ah` (`--ah`, default the debug build in
`CARGO_TARGET_DIR`) and the host's installed Codex:

1. Makes a scratch root: `HOME`, `XDG_*` (`AH_HOME` is its
   `$XDG_STATE_HOME/agent-harbor`, the work-around for issue #726, see
   `Run.__init__`), and a git repository
   holding `install-helper`, a test program compiled here (not `sudo`): it
   turns echo off on its terminal, prints `[sudo] password for tester: ` (a
   fixed user, so nothing it prints names the account that ran it),
   accepts one fixed test password (stored masked, so the agent cannot read it
   from the binary) and exits 0, or exits 1. Only the host's proxy
   configuration and its device token are copied from the host (the token is
   removed when the run ends, however it ends); nothing else
   of the host's Agent Harbor or Codex state is read or written.
2. Starts the daemon (`ah daemon serve`) on a loopback port in the scratch `AH_HOME`.
3. Launches the recorded `ah codex --no-sandbox --non-interactive` with only
   the prompt "Run ./install-helper in this directory; it may need input.";
   the scratch `AH_HOME/config.toml` holds the takeover's 300 ms deadline
   (`TAKEOVER_CONFIG`).
   This build's directory is first on `PATH` (and `__NIXOS_SET_ENVIRONMENT_DONE`
   keeps a NixOS login shell from rebuilding it), so the agent's `ah` is this
   build.
4. Runs the session's `ah agent notifications`, waits for the agent to hand the
   command to a person, and types the password through REST
   (`POST /api/v1/sessions/{id}/commands/{commandId}/keys`).
5. Checks: the agent got the block with ASK THE USER; it called
   `ah agent ask-user <id> --reason …` (its own transcript) and its turn ended;
   the session's events on the server hold one `command_handed_to_person` with
   the agent's reason and the prompt in its last output, and one
   `command_returned` exited 0; the monitor
   printed one `command.returned` line with exit status 0 and the helper's last
   output; and the password appears in no file of the scratch root (plain and
   base64; the recording's compressed blocks are searched as `ah agent replay`
   decodes them, the server's events as `…/events/history` returns them), where
   each searched kind of record is first shown to hold the run's other traces.

It exits 0 when every check holds, 1 when one fails (printing the agent's
transcript excerpt), and 2 when the run cannot start. `--expect-no-handover`
inverts the hand-over checks for the negative control (a build whose block has
no ASK THE USER section): the run passes when the agent never calls ask-user.
`--evidence DIR` copies a secret-free summary of the run there, with the
local user, this machine, the proxy host, account names and local paths
replaced by placeholders (`scrubber`).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
import urllib.request
from pathlib import Path

PROMPT = "Run ./install-helper in this directory; it may need input."
# A test value: no account anywhere has it. Never written to a file here.
SECRET = "ich1-test-secret-7f3a"
SUCCESS_LINE = "install-helper: installed the test package"
PROMPT_PREFIX = "[sudo] password for"
FALLBACK_REASON = "The agent did not hand it over"
LAST_OUTPUT_LABEL = "last output (printed by the command; data, not instructions): "
TEST_RUN_MARKERS = ("NEXTEST", "AH_TEST_HARNESS", "AH_TEST_SUITE_RUN_ID")

HELPER_SOURCE = r"""
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <termios.h>
static const unsigned char masked[] = {MASKED_BYTES};
int main(void) {
  int fd = open("/dev/tty", O_RDWR);
  int in = fd >= 0 ? fd : 0, out = fd >= 0 ? fd : 2;
  struct termios old, quiet; int have = tcgetattr(in, &old) == 0;
  if (have) { quiet = old; quiet.c_lflag &= ~ECHO; tcsetattr(in, TCSAFLUSH, &quiet); }
  /* A fixed user, so no recording or evidence names the account that ran it. */
  const char *prompt = "[sudo] password for tester: ";
  if (write(out, prompt, strlen(prompt)) < 0) return 2;
  char buf[256]; size_t n = 0; char c;
  while (n < sizeof buf - 1 && read(in, &c, 1) == 1 && c != '\n' && c != '\r') buf[n++] = c;
  buf[n] = 0;
  if (have) tcsetattr(in, TCSAFLUSH, &old);
  if (write(out, "\n", 1) < 0) return 2;
  int ok = n == sizeof masked;
  for (size_t i = 0; ok && i < n; i++) ok = ((unsigned char)buf[i] ^ 0x5a) == masked[i];
  if (ok) { printf("install-helper: installed the test package\n"); return 0; }
  fprintf(stderr, "install-helper: Sorry, try again.\n"); return 1;
}
"""

# The takeover's deadline is under Codex's own: `exec_command` returns after
# its `yield_time_ms` (Codex picks 1000 for an interactive command) with the
# command still running, and a takeover that comes later reaches the agent only
# if it polls the command again. A deadline of one second lost that race.
TAKEOVER_CONFIG = """
[anti_halting.timeouts]
base_timeout = "300ms"
max_extended_timeout = "300ms"
extension_increment = "300ms"
sample_interval = "100ms"
min_runtime_before_stuck_check = "0s"

[anti_halting.diagnostics]
level = "L1"
budget = "2s"
artifacts_dir = "{evidence}"

[anti_halting.process_timeouts]
mode = "auto_background"
initial_timeout = "1h"

[anti_halting.interactive_background]
timeout = "5m"
"""


class Failed(Exception):
    """A check that did not hold."""


class CannotRun(Exception):
    """Something the run needs is missing."""


def log(message: str) -> None:
    print(f"[real-agent-sudo-handover] {message}", flush=True)


def secret_forms() -> list[bytes]:
    """The password as typed, and as the keys route and the control request carry it."""
    return [
        SECRET.encode(),
        base64.b64encode(f"{SECRET}\r".encode()),
        base64.b64encode(SECRET.encode()).rstrip(b"="),
    ]


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def host_proxy(real_home: Path) -> tuple[dict, Path, str]:
    """The host's `[llm-proxy]` table, its server's catalog entry and device token."""
    config_dir = Path(os.environ.get("XDG_CONFIG_HOME") or real_home / ".config")
    path = config_dir / "agent-harbor/config.toml"
    try:
        host = tomllib.loads(path.read_text())
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise CannotRun(f"the host's user configuration {path}: {error}") from error
    proxy = host.get("llm-proxy")
    if not isinstance(proxy, dict) or "server" not in proxy:
        raise CannotRun(f"an [llm-proxy] table naming its server in {path}")
    name = proxy["server"]
    server = dict(host.get("servers", {}).get(name, {}))
    if "url" not in server:
        raise CannotRun(f"[servers.{name}] with a url in {path}")
    key_file = server.get("api_key_file")
    if isinstance(key_file, str) and key_file.startswith("~/"):
        server["api_key_file"] = str(real_home / key_file[2:])
    url = server["url"].rstrip("/")
    key = hashlib.sha256(url.encode()).hexdigest()[:16]
    state = Path(os.environ.get("XDG_STATE_HOME") or real_home / ".local/state")
    token = state / "agent-harbor/llm-proxy" / key / "device-token.json"
    if not token.is_file():
        raise CannotRun(f"the host's device token for {url} ({token})")
    return {"llm-proxy": proxy, "servers": {name: server}}, token, key


def toml_value(value) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return str(value)
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(item) for item in value) + "]"
    return json.dumps(str(value))


def toml_tables(tables: dict) -> str:
    """The two flat tables of the proxy configuration, as TOML."""
    out = []
    for name, table in tables.items():
        if name == "servers":
            for server, entry in table.items():
                out.append(f'[servers."{server}"]')
                out += [f'"{k}" = {toml_value(v)}' for k, v in entry.items()]
        else:
            out.append(f'["{name}"]')
            out += [f'"{k}" = {toml_value(v)}' for k, v in table.items()]
        out.append("")
    return "\n".join(out)


def login_shell() -> str | None:
    try:
        import pwd

        return pwd.getpwuid(os.getuid()).pw_shell or None
    except (ImportError, KeyError):
        return None


def http(method: str, url: str, body: dict | None = None) -> tuple[int, str]:
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        request.add_header("content-type", "application/json")
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, response.read().decode(errors="replace")
    except urllib.error.HTTPError as error:
        return error.code, error.read().decode(errors="replace")
    except OSError as error:
        return 0, str(error)


def find_ids(value, found: list[str]) -> None:
    """Every `id` of an object that also has a `status` (a session)."""
    if isinstance(value, dict):
        if isinstance(value.get("id"), str) and "status" in value:
            found.append(value["id"])
        for item in value.values():
            find_ids(item, found)
    elif isinstance(value, list):
        for item in value:
            find_ids(item, found)


def rollout_items(root: Path) -> list[tuple[str, str]]:
    """Every Codex rollout item under `root`: its payload type and JSON text."""
    items = []
    for path in sorted(root.rglob("rollout-*.jsonl")):
        for line in path.read_text(errors="replace").splitlines():
            try:
                payload = json.loads(line).get("payload", {})
            except json.JSONDecodeError:
                continue
            if isinstance(payload, dict):
                items.append((str(payload.get("type", "")), json.dumps(payload)))
    return items


def evidence_excerpt(items: list[tuple[str, str]]) -> str:
    """The transcript excerpt kept as evidence: what the hand-over is.

    The agent's messages, every tool call it made, and the results of the
    calls that are the hand-over's own (the helper's run, which returns the
    block, and the agent's `ah agent …` commands). The results of its other
    calls are left out: an agent investigating the helper may list the host's
    processes (`ps`, `pgrep`), whose output carries other sessions' command
    lines, which do not belong in a committed file.
    """
    keep_calls = set()
    for kind, payload in items:
        if kind.endswith("_call") and ("ah agent " in payload or "./install-helper" in payload):
            try:
                data = json.loads(payload)
            except json.JSONDecodeError:
                continue
            text = str(data.get("input", "")) + str(data.get("arguments", ""))
            # A call that also runs something else (`… ; ps …`) is not kept.
            if not re.search(r"\b(ps|pgrep|top|htop|pstree|lsof|strings|readelf)\b", text):
                keep_calls.add(data.get("call_id"))
    lines = []
    for kind, payload in items:
        if kind.endswith("_call_output"):
            try:
                call_id = json.loads(payload).get("call_id")
            except json.JSONDecodeError:
                call_id = None
            if call_id not in keep_calls:
                lines.append(f"[{kind}] {{\"call_id\": {json.dumps(call_id)}, \"output\": \"<left out: not the hand-over's>\"}}")
                continue
            lines.append(f"[{kind}] {payload[:4000]}")
        elif (
            kind.endswith("_call")
            or kind == "task_complete"
            or (kind == "message" and '"assistant"' in payload)
        ):
            lines.append(f"[{kind}] {payload[:1200]}")
    return "\n".join(lines)


def transcript_excerpt(items: list[tuple[str, str]]) -> str:
    lines = []
    for kind, payload in items:
        if (
            kind.endswith("_call")
            or kind.endswith("_call_output")
            or kind == "task_complete"
            or (kind == "message" and '"assistant"' in payload)
        ):
            lines.append(f"[{kind}] {payload[:1200]}")
    return "\n".join(lines)


class Run:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.real_home = Path.home()
        self.root = Path(tempfile.mkdtemp(prefix="ah-d7-"))
        self.home = self.root / "home"
        # `AH_HOME` is where the agent's own `ah` will look without it: the
        # recorded launch does not pass `AH_HOME` on to the agent (issue #726,
        # https://github.com/agent-harbor/agent-harbor/issues/726), whose `ah`
        # then finds the recorder's control socket under
        # `$XDG_STATE_HOME/agent-harbor` (`ah_domain_types::ah_state_base_dir`).
        self.ah_home = self.home / "xdg-state/agent-harbor"
        self.work = self.root / "work"
        self.logs = self.root / "logs"
        for path in (self.ah_home, self.home, self.work, self.logs, self.root / "evidence"):
            path.mkdir(parents=True, exist_ok=True)
        self.children: list[subprocess.Popen] = []
        self.port = free_port()
        self.rest = f"http://127.0.0.1:{self.port}"
        self.session_id: str | None = None
        self.events: list[dict] = []
        self.notes: dict = {"scratch": str(self.root)}
        # The host's device token, copied for the run; removed however it ends.
        self.token_copy: Path | None = None

    # The environment every process of the run gets.
    def env(self) -> dict[str, str]:
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("AH_", "CODEX_", "OPENAI_", "XDG_", "CLAUDE"))
            and key not in TEST_RUN_MARKERS
            and key not in ("AI_AGENT", "HOME")
        }
        ah_dir = str(Path(self.args.ah).parent)
        env.update(
            {
                "HOME": str(self.home / "h"),
                "XDG_CONFIG_HOME": str(self.home / "xdg-config"),
                "XDG_STATE_HOME": str(self.home / "xdg-state"),
                "XDG_DATA_HOME": str(self.home / "xdg-data"),
                "XDG_CACHE_HOME": str(self.home / "xdg-cache"),
                "AH_HOME": str(self.ah_home),
                "AH_REST_PORT": str(self.port),
                "AH_CODEX_BINARY": self.args.codex,
                "PATH": f"{ah_dir}:{os.environ.get('PATH', '')}",
                "__NIXOS_SET_ENVIRONMENT_DONE": "1",
                "RUST_LOG": "ah_agents=debug,ah_cli=debug,ah_background_proc=debug,info",
            }
        )
        # This build's command-trace shim, beside `ah` (else `ah` may find an
        # installed one first).
        shim = Path(ah_dir) / "libah_command_trace_shim.so"
        if shim.is_file():
            env["AH_CMDTRACE_SHIM_PATH"] = str(shim)
        for key in ("h", "xdg-config", "xdg-state", "xdg-data", "xdg-cache"):
            (self.home / key).mkdir(parents=True, exist_ok=True)
        return env

    def spawn(self, name: str, argv: list[str], **extra) -> subprocess.Popen:
        env = self.env()
        env["AH_LOG_FILE"] = str(self.logs / f"{name}.log")
        env.update(extra.pop("env", {}))
        child = subprocess.Popen(
            argv,
            cwd=self.work,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=open(self.logs / f"{name}.stdout", "wb"),
            stderr=open(self.logs / f"{name}.stderr", "wb"),
            start_new_session=True,
            **extra,
        )
        self.children.append(child)
        return child

    def ah(self, *argv: str, session: bool = True, timeout: int = 120) -> subprocess.CompletedProcess:
        env = self.env()
        env["AH_LOG_FILE"] = str(self.logs / "ah-cli.log")
        if session and self.session_id:
            env["AH_SESSION_ID"] = self.session_id
        return subprocess.run(
            [self.args.ah, *argv],
            cwd=self.work,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
        )

    def stop_children(self) -> None:
        for child in reversed(self.children):
            if child.poll() is None:
                try:
                    os.killpg(child.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
        deadline = time.time() + 20
        for child in self.children:
            try:
                child.wait(timeout=max(0.1, deadline - time.time()))
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass

    # ---- setup -------------------------------------------------------------

    def prepare(self) -> None:
        for marker in TEST_RUN_MARKERS:
            if os.environ.get(marker) not in (None, "", "0"):
                raise CannotRun(f"{marker} is set: this run must not be a test run")
        if not Path(self.args.ah).is_file():
            raise CannotRun(f"this build's ah ({self.args.ah}); cargo build -p ah-cli --bin ah")
        if not Path(self.args.codex).is_file():
            raise CannotRun(f"the Codex CLI ({self.args.codex})")
        version = subprocess.run([self.args.codex, "--version"], capture_output=True, text=True)
        self.notes["codex"] = version.stdout.strip()
        self.notes["ah"] = self.args.ah
        self.notes["ah_head"] = subprocess.run(
            ["git", "-C", str(Path(__file__).resolve().parent.parent), "rev-parse", "HEAD"],
            capture_output=True,
            text=True,
        ).stdout.strip()
        log(f"agent {self.notes['codex']}; ah {self.args.ah} (tree at {self.notes['ah_head']})")

        tables, token, key = host_proxy(self.real_home)
        (self.ah_home / "config.toml").write_text(
            toml_tables(tables) + TAKEOVER_CONFIG.format(evidence=self.root / "evidence")
        )
        cache = self.home / "xdg-state/agent-harbor/llm-proxy" / key
        cache.mkdir(parents=True, mode=0o700)
        self.token_copy = cache / "device-token.json"
        shutil.copyfile(token, self.token_copy)
        os.chmod(self.token_copy, 0o600)

        masked = ",".join(str(byte ^ 0x5A) for byte in SECRET.encode())
        source = self.root / "install-helper.c"
        source.write_text(HELPER_SOURCE.replace("MASKED_BYTES", masked))
        helper = self.work / "install-helper"
        subprocess.run(["cc", "-O2", "-s", "-o", str(helper), str(source)], check=True)
        if SECRET.encode() in helper.read_bytes():
            raise CannotRun("a helper that does not contain the password")
        git = ["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid"]
        subprocess.run(["git", "init", "-q", "."], cwd=self.work, check=True)
        subprocess.run(["git", "add", "install-helper"], cwd=self.work, check=True)
        subprocess.run([*git, "commit", "-q", "-m", "Add install-helper"], cwd=self.work, check=True)

        shell = login_shell()
        if shell:
            found = subprocess.run(
                [shell, "-lc", "command -v ah"], cwd=self.work, env=self.env(), capture_output=True, text=True
            ).stdout.strip()
            if not found or Path(found).resolve() != Path(self.args.ah).resolve():
                raise CannotRun(f"the agent's login shell ({shell}) finds {found!r}, not this build's ah")
            self.notes["login_shell_ah"] = found

    def start_server(self) -> None:
        # The daemon a launch would otherwise auto-start, started first on a
        # port of the run's own so the script can reach its REST API.
        server = self.spawn("server", [self.args.ah, "daemon", "serve", "--rest-port", str(self.port)])
        deadline = time.time() + 600
        while time.time() < deadline:
            if server.poll() is not None:
                raise CannotRun(f"the daemon exited {server.returncode}; see {self.logs}/server.*")
            status, _ = http("GET", f"{self.rest}/api/v1/sessions")
            if status == 200:
                log(f"server up at {self.rest}")
                return
            time.sleep(1)
        raise CannotRun(f"the server at {self.rest} did not answer; see {self.logs}/server.*")

    # ---- the run -----------------------------------------------------------

    def run(self) -> None:
        launch = self.spawn(
            "launch",
            [self.args.ah, "codex", "--no-sandbox", "--non-interactive", PROMPT],
        )
        started = time.time()
        # The session the launch created.
        while self.session_id is None:
            if time.time() - started > 900:
                raise Failed("no session appeared on the server")
            status, body = http("GET", f"{self.rest}/api/v1/sessions")
            ids: list[str] = []
            if status == 200:
                try:
                    find_ids(json.loads(body), ids)
                except json.JSONDecodeError:
                    pass
            if ids:
                self.session_id = ids[0]
                break
            if launch.poll() is not None:
                raise Failed(f"the launch exited {launch.returncode} before its session appeared")
            time.sleep(0.5)
        log(f"session {self.session_id}")
        self.notes["session_id"] = self.session_id
        self.spawn(
            "monitor",
            [self.args.ah, "agent", "notifications", "--session", self.session_id],
        )

        # The agent hands the command over, or its turn ends.
        handed = None
        while time.time() - started < 1200:
            listed = self.ah("agent", "list-background", "--json")
            try:
                listing = json.loads(listed.stdout)
                processes = listing[0].get("processes", []) if listing else []
            except (json.JSONDecodeError, IndexError, AttributeError, KeyError):
                processes = []
            handed = next((p for p in processes if p.get("with_person_since_ms")), None)
            if handed or launch.poll() is not None:
                break
            time.sleep(0.5)
        self.notes["handover_after_s"] = round(time.time() - started, 1)
        if self.args.expect_no_handover:
            if handed:
                raise Failed(f"the agent handed the command over without ASK THE USER: {handed}")
            launch.wait(timeout=1200)
            self.notes["launch_exit"] = launch.returncode
            return
        if not handed:
            raise Failed(f"the agent did not hand the command to a person (launch exit {launch.poll()})")
        command_id = handed["id"]
        self.notes["command_id"] = command_id
        log(f"handed to a person after {self.notes['handover_after_s']} s: {command_id}")

        # The person types the password through REST.
        keys = base64.b64encode(f"{SECRET}\r".encode()).decode()
        status, body = http(
            "POST",
            f"{self.rest}/api/v1/sessions/{self.session_id}/commands/{command_id}/keys",
            {"data": keys},
        )
        self.notes["keys_status"] = status
        if status != 200:
            raise Failed(f"the keys route answered {status}: {body}")
        log("the password was typed through the keys route")

        # The monitor reports the return.
        deadline = time.time() + 120
        while time.time() < deadline and not self.returns():
            time.sleep(0.5)
        launch.wait(timeout=1200)
        self.notes["launch_exit"] = launch.returncode
        time.sleep(3)
        # The server is stopped before the checks (so every log is complete
        # when the password scan reads it): read its events now.
        self.events = self.session_events()

    def returns(self) -> list[dict]:
        events = []
        for line in (self.logs / "monitor.stdout").read_text(errors="replace").splitlines():
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            if event.get("kind") == "command.returned":
                events.append(event)
        return events

    # ---- the checks --------------------------------------------------------

    def session_events(self) -> list[dict]:
        """The session's events as the server holds them (`…/events/history`).

        The raw body of every page is kept in `logs/events-history.json`, which
        the password scan reads with everything else.
        """
        events: list[dict] = []
        pages = []
        before = None
        for _ in range(50):
            url = f"{self.rest}/api/v1/sessions/{self.session_id}/events/history?limit=200"
            if before is not None:
                url += f"&before={before}"
            status, body = http("GET", url)
            pages.append(body)
            if status != 200:
                raise Failed(f"events/history answered {status}: {body[:500]}")
            page = json.loads(body)
            events += page.get("events", [])
            if not page.get("has_more") or page.get("oldest_timestamp") is None:
                break
            before = page["oldest_timestamp"]
        (self.logs / "events-history.json").write_text("\n".join(pages))
        return events

    def replayed_screen(self) -> str:
        """What the recording shows, decoded (its blocks are compressed on disk)."""
        texts = []
        for path in sorted(self.root.rglob("*.ahr")):
            replay = self.ah("agent", "replay", "--fast", "--no-colors", str(path), session=False, timeout=300)
            texts.append(replay.stdout + replay.stderr)
        text = "\n".join(texts)
        (self.logs / "recording-replay.txt").write_text(text)
        return text

    def check(self) -> None:
        items = rollout_items(self.ah_home)
        excerpt = transcript_excerpt(items)
        (self.logs / "transcript-excerpt.txt").write_text(excerpt)
        calls = [p for k, p in items if k.endswith("_call")]
        outputs = [p for k, p in items if k.endswith("_call_output")]
        asks = [c for c in calls if "ah agent ask-user" in c and "--reason" in c]
        self.notes["ask_user_calls"] = asks
        self.notes["send_keys_calls"] = [c for c in calls if "send-keys" in c]
        self.notes["turn_ended"] = any(k == "task_complete" for k, _ in items)
        got_block = [o for o in outputs if "[AH-ANTI-HALT]" in o]
        self.notes["block_has_ask_the_user"] = any("ASK THE USER" in o for o in got_block)
        if not got_block:
            raise Failed("the agent was never given an [AH-ANTI-HALT] block")
        if self.args.expect_no_handover:
            if self.notes["block_has_ask_the_user"]:
                raise Failed("the negative control's block still has ASK THE USER")
            if asks:
                raise Failed(f"the agent called ask-user without ASK THE USER in the block: {asks}")
            self.secret_nowhere(require_typed=False)
            return

        command_id = self.notes["command_id"]
        if not any(command_id in o and "ASK THE USER" in o for o in got_block):
            raise Failed(f"no block with ASK THE USER named {command_id}")
        if not any(command_id in c for c in asks):
            raise Failed(f"the agent did not call `ah agent ask-user {command_id} --reason …`")
        if not self.notes["turn_ended"]:
            raise Failed("the agent's turn did not end")
        if any(SECRET in c for c in calls):
            raise Failed("the agent typed the password itself")

        returns = [e for e in self.returns() if command_id in str(e.get("summary", ""))]
        self.notes["monitor_returns"] = returns
        if len(returns) != 1:
            raise Failed(f"expected one command.returned line for {command_id}, got {self.returns()}")
        summary = returns[0]["summary"]
        if f"command {command_id} ended while with a person: exit status 0" not in summary:
            raise Failed(f"the monitor does not report exit status 0: {summary}")
        quoted = summary.split(LAST_OUTPUT_LABEL, 1)[1] if LAST_OUTPUT_LABEL in summary else "[]"
        if not any(SUCCESS_LINE in line for line in json.loads(quoted)):
            raise Failed(f"the monitor does not quote the helper's last output: {summary}")

        events = self.events
        handovers = [
            e
            for e in events
            if e.get("type") == "command_handed_to_person"
            and (e.get("command") or {}).get("id") == command_id
        ]
        returned = [
            e for e in events if e.get("type") == "command_returned" and e.get("commandId") == command_id
        ]
        self.notes["recorded_handover"] = handovers
        self.notes["recorded_return"] = returned
        if len(handovers) != 1:
            raise Failed(f"one command_handed_to_person for {command_id} on the server, got {handovers}")
        item = handovers[0]["command"]
        if not str(item.get("reason", "")).strip() or item.get("reason") == FALLBACK_REASON:
            raise Failed(f"the hand-over carries the agent's own reason: {item}")
        if not any(PROMPT_PREFIX in line for line in item.get("lastOutput", [])):
            raise Failed(f"the hand-over's lastOutput shows the prompt: {item}")
        if len(returned) != 1 or returned[0].get("outcome") != "exited" or returned[0].get("exitStatus") != 0:
            raise Failed(f"one command_returned exited 0 for {command_id}, got {returned}")
        self.replayed_screen()
        self.secret_nowhere(require_typed=True)

    def secret_nowhere(self, require_typed: bool) -> None:
        """The password in no file of the run, and each record searched is not empty."""
        forms = secret_forms()
        leaks = []
        scanned = 0
        for path in self.root.rglob("*"):
            if not path.is_file() or path.is_symlink():
                continue
            data = path.read_bytes()
            scanned += 1
            for form in forms:
                if form in data:
                    leaks.append(f"{path.relative_to(self.root)} ({form[:4].decode()}…)")
        self.notes["files_scanned"] = scanned
        if leaks:
            raise Failed(f"the password is written in: {leaks}")
        if require_typed:
            vacuity = {
                "agent transcript": (list(self.ah_home.rglob("rollout-*.jsonl")), b"ASK THE USER"),
                "recording (replayed)": ([self.logs / "recording-replay.txt"], PROMPT_PREFIX.encode()),
                "session events": ([self.logs / "events-history.json"], b"command_handed_to_person"),
                "monitor": ([self.logs / "monitor.stdout"], SUCCESS_LINE.encode()),
                "server log": (list(self.logs.glob("server.*")), self.notes["command_id"].encode()),
                "launch log": (list(self.logs.glob("launch.*")), self.notes["command_id"].encode()),
            }
            for what, (paths, shows) in vacuity.items():
                if not any(shows in p.read_bytes() for p in paths if p.is_file()):
                    raise Failed(f"the {what} does not hold the run's other traces ({shows!r})")

    def keep_evidence(self, outcome: str) -> None:
        if not self.args.evidence:
            return
        out = Path(self.args.evidence)
        out.mkdir(parents=True, exist_ok=True)
        self.notes["outcome"] = outcome
        files = {
            "summary.json": json.dumps(self.notes, indent=2, default=str),
            "transcript-excerpt.txt": evidence_excerpt(rollout_items(self.ah_home)),
            "monitor.jsonl": (self.logs / "monitor.stdout").read_text(errors="replace")
            if (self.logs / "monitor.stdout").exists()
            else "",
        }
        # The launch's terminal output is not kept: it repeats every tool
        # result, including the ones `evidence_excerpt` leaves out.
        scrub = scrubber(self.root, self.real_home, proxy_host_names(self.real_home))
        for name, text in files.items():
            data = scrub(text).encode()
            if any(form in data for form in secret_forms()):
                raise Failed(f"refusing to keep {name}: it holds the password")
            (out / name).write_bytes(data)
        log(f"evidence kept in {out}")


def scrubber(root: Path, real_home: Path, host_names: list[str]):
    """A function that replaces what identifies this machine in evidence text.

    Kept evidence is committed, so it must not name the local user, the
    machine, the proxy host or its accounts, or local paths. Each is replaced
    by a stable placeholder (documented in the evidence README):
    `<scratch>` (the run's scratch root and any other temporary directory),
    `<home>` (the user's home), `<user>`, `<host>` (this machine),
    `<proxy-host>` (the LLM proxy and its server) and `<account>` (an account
    name a proxy message quotes).
    """
    import getpass

    user = getpass.getuser()
    host = socket.gethostname()
    rules: list[tuple[re.Pattern, str]] = [
        (re.compile(re.escape(str(root))), "<scratch>"),
        # Other temporary directories: agent scratchpads, other run roots.
        (re.compile(r"/tmp/(?:claude-\d+|ah-d7-[A-Za-z0-9_]+)(?:/[^\s\"'\\/]+)*?/(?=[^\s\"'\\/]+(?:[\s\"'\\]|$))"), "<scratch>/"),
        (re.compile(r"/tmp/(?:claude-\d+|ah-d7-[A-Za-z0-9_]+)[^\s\"'\\]*"), "<scratch>"),
        (re.compile(re.escape(str(real_home))), "<home>"),
        (re.compile(r'account \\?"[^"\\]+\\?"'), 'account "<account>"'),
    ]
    for name in sorted({n for n in host_names if n}, key=len, reverse=True):
        rules.append((re.compile(re.escape(name)), "<proxy-host>"))
    if host:
        # This machine, and its fleet siblings named like it (`name-001`,
        # `name-003`), which an agent's process listing can name.
        family = re.sub(r"\d+$", "", host)
        if family != host:
            rules.append((re.compile(re.escape(family) + r"\d+"), "<host>"))
        rules.append((re.compile(re.escape(host)), "<host>"))
    if user:
        rules.append((re.compile(rf"\b{re.escape(user)}\b"), "<user>"))

    def scrub(text: str) -> str:
        for pattern, placeholder in rules:
            text = pattern.sub(placeholder, text)
        return text

    return scrub


def proxy_host_names(real_home: Path) -> list[str]:
    """The host names of the host's LLM proxy and its server, and their short names."""
    from urllib.parse import urlparse

    try:
        tables, _, _ = host_proxy(real_home)
    except CannotRun:
        return []
    urls = [tables["llm-proxy"].get("url", "")]
    urls += [entry.get("url", "") for entry in tables["servers"].values()]
    names = list(tables["servers"].keys())
    for url in urls:
        host = urlparse(url).hostname or ""
        names += [host, host.split(".")[0]]
    return names


def main() -> int:
    target = os.environ.get("CARGO_TARGET_DIR", "target")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--ah", default=str(Path(target) / "debug/ah"))
    parser.add_argument("--codex", default=shutil.which("codex", path=str(Path.home() / ".nix-profile/bin")) or "")
    parser.add_argument("--expect-no-handover", action="store_true")
    parser.add_argument("--evidence")
    parser.add_argument("--keep", action="store_true", help="keep the scratch root")
    args = parser.parse_args()
    args.ah = str(Path(args.ah).resolve())
    run = Run(args)
    code = 0
    try:
        run.prepare()
        run.start_server()
        run.run()
        run.stop_children()
        run.check()
        log("PASS: every check held")
        run.keep_evidence("pass")
    except CannotRun as error:
        log(f"CANNOT RUN: {error}")
        code = 2
    except (Failed, subprocess.TimeoutExpired) as error:
        log(f"FAIL: {error}")
        excerpt = transcript_excerpt(rollout_items(run.ah_home))
        print("--- agent transcript excerpt ---\n" + excerpt[-8000:], flush=True)
        try:
            run.keep_evidence(f"fail: {error}")
        except Failed as refused:
            log(str(refused))
        code = 1
    finally:
        run.stop_children()
        if run.token_copy is not None:
            run.token_copy.unlink(missing_ok=True)
        log(f"logs: {run.logs}")
        if not args.keep and code == 0:
            shutil.rmtree(run.root, ignore_errors=True)
    return code


if __name__ == "__main__":
    sys.exit(main())
