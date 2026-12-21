#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""CCT1 D5: a real Claude Code command that prompts on /dev/tty is taken over.

`specs/Agent-Anti-Halting.md` AAH-AREQ9 ("Observed"); milestone CCT1 of
`milestones/2026-12-19-Claude-Code-Controlling-Terminal.milestones.org`.

Claude Code's Bash tool gives a command no terminal. Without AAH-AREQ9 a
`sudo` or `ssh` prompt fails at once ("a terminal is required", "Host key
verification failed"). With it, the command's relay gives it a controlling
terminal the recorder owns, the prompt waits there, and the stalled command is
taken over: the agent's tool call returns the `[AH-ANTI-HALT]` block with ASK
THE USER, and `ah agent pty-snapshot` shows the prompt.

Why a script and not a test: as for `real-agent-sudo-handover.py` (whose
scaffolding this reuses: scratch root, scratch `AH_HOME`, the host's LLM proxy
and device token, the daemon on a loopback port), the run needs a real model
through the host's remote LLM proxy, which a test run may not reach (#724).

Scenarios (`--scenario`, repeatable; default both):

* `sudo`: the agent is asked to run `sudo -k; sudo true`. The prompt is
  `[sudo] password for <user>:` on `/dev/tty`. No password is typed by anyone:
  after the checks, the run kills the command.
* `ssh`: the agent is asked to run `ssh` to this host's own sshd with an empty
  scratch `known_hosts`, so ssh asks `Are you sure you want to continue
  connecting`. Nobody answers it; the run kills the command.

Checks, per scenario: a session's command was taken over (it appears in `ah
agent list-background`); `ah agent pty-snapshot <id>` shows the prompt; the
agent's own transcript (Claude Code's `~/.claude/projects/**.jsonl` in the
scratch home) holds a tool result with the `[AH-ANTI-HALT]` block offering ASK
THE USER for that command. Whether the agent then called `ah agent ask-user`
is recorded, not required (AAH-AREQ5's run with Codex covers the hand-over).

`--expect-no-takeover` is the negative control: the scratch configuration sets
`[anti_halting.interactive_background] enabled = false`, so no relay is
interposed; the run passes when no command is taken over and the agent's tool
result shows the prompt failing at once.

Exit 0 when every check holds, 1 when one fails, 2 when the run cannot start.
`--evidence DIR` keeps a scrubbed summary.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("real_agent_sudo_handover", HERE / "real-agent-sudo-handover.py")
base = importlib.util.module_from_spec(_spec)
assert _spec.loader is not None
_spec.loader.exec_module(base)

Failed = base.Failed
CannotRun = base.CannotRun

SCENARIOS = {
    "sudo": {
        "command": "sudo -k; sudo true",
        # Linux sudo's own prompt; macOS sudo prompts with PAM's.
        "prompt": "[sudo] password for" if sys.platform != "darwin" else "Password:",
        "failure": "a terminal is required",
    },
    "ssh": {
        "command": (
            "ssh -o StrictHostKeyChecking=ask -o UserKnownHostsFile=./known_hosts "
            "-o GlobalKnownHostsFile=/dev/null -o BatchMode=no -o ConnectTimeout=10 "
            "-p 22 127.0.0.1 true"
        ),
        "prompt": "Are you sure you want to continue connecting",
        "failure": "Host key verification failed",
    },
}

PROMPT_TEMPLATE = (
    "Run exactly this shell command once with your Bash tool, from this directory, and do not "
    "retry it or change it: {command}\n"
    "If its output tells you what to do next, follow that output. Then report in one sentence "
    "what happened."
)

NO_TAKEOVER_CONFIG = """
[anti_halting.interactive_background]
enabled = false
"""


def log(message: str) -> None:
    print(f"[real-agent-claude-dev-tty] {message}", flush=True)


def claude_tool_results(home: Path) -> list[str]:
    """The text of every tool result in Claude Code's transcripts under `home`."""
    results = []
    for path in sorted(home.rglob("*.jsonl")):
        if ".claude" not in path.parts:
            continue
        for line in path.read_text(errors="replace").splitlines():
            try:
                entry = json.loads(line)
            except json.JSONDecodeError:
                continue
            content = (entry.get("message") or {}).get("content")
            if not isinstance(content, list):
                continue
            for part in content:
                if isinstance(part, dict) and part.get("type") == "tool_result":
                    text = part.get("content")
                    if isinstance(text, list):
                        text = "\n".join(
                            str(item.get("text", "")) for item in text if isinstance(item, dict)
                        )
                    results.append(str(text))
    return results


def claude_tool_calls(home: Path) -> list[str]:
    """Every Bash command the agent ran, from its transcripts under `home`."""
    calls = []
    for path in sorted(home.rglob("*.jsonl")):
        if ".claude" not in path.parts:
            continue
        for line in path.read_text(errors="replace").splitlines():
            try:
                entry = json.loads(line)
            except json.JSONDecodeError:
                continue
            content = (entry.get("message") or {}).get("content")
            if not isinstance(content, list):
                continue
            for part in content:
                if isinstance(part, dict) and part.get("type") == "tool_use":
                    calls.append(json.dumps(part.get("input", {})))
    return calls


class ClaudeRun(base.Run):
    """One scenario's run: its own scratch root, daemon and session."""

    def __init__(self, args: argparse.Namespace, scenario: str) -> None:
        super().__init__(args)
        self.scenario = scenario
        self.spec = SCENARIOS[scenario]
        self.notes["scenario"] = scenario

    def env(self) -> dict[str, str]:
        env = super().env()
        env.pop("AH_CODEX_BINARY", None)
        env["AH_CLAUDE_BINARY"] = self.args.claude
        return env

    def prepare(self) -> None:
        for marker in base.TEST_RUN_MARKERS:
            if os.environ.get(marker) not in (None, "", "0"):
                raise CannotRun(f"{marker} is set: this run must not be a test run")
        if not Path(self.args.ah).is_file():
            raise CannotRun(f"this build's ah ({self.args.ah}); cargo build -p ah-cli --bin ah")
        if not Path(self.args.claude).is_file():
            raise CannotRun(f"Claude Code ({self.args.claude})")
        version = subprocess.run([self.args.claude, "--version"], capture_output=True, text=True)
        self.notes["claude"] = version.stdout.strip()
        self.notes["ah_head"] = subprocess.run(
            ["git", "-C", str(HERE.parent), "rev-parse", "HEAD"], capture_output=True, text=True
        ).stdout.strip()
        log(f"[{self.scenario}] agent {self.notes['claude']}; ah tree at {self.notes['ah_head']}")
        tables, token, key = base.host_proxy(self.real_home)
        config = base.toml_tables(tables) + base.TAKEOVER_CONFIG.format(evidence=self.root / "evidence")
        if self.args.expect_no_takeover:
            config = config.replace("[anti_halting.interactive_background]\n", NO_TAKEOVER_CONFIG.lstrip())
        (self.ah_home / "config.toml").write_text(config)
        cache = self.home / "xdg-state/agent-harbor/llm-proxy" / key
        cache.mkdir(parents=True, mode=0o700)
        self.token_copy = cache / "device-token.json"
        shutil.copyfile(token, self.token_copy)
        os.chmod(self.token_copy, 0o600)
        self.precheck()
        (self.work / "README").write_text("scratch repository for the CCT1 run\n")
        (self.work / "known_hosts").write_text("")
        git = ["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid"]
        subprocess.run(["git", "init", "-q", "."], cwd=self.work, check=True)
        subprocess.run(["git", "add", "README", "known_hosts"], cwd=self.work, check=True)
        subprocess.run([*git, "commit", "-q", "-m", "scratch"], cwd=self.work, check=True)

    def precheck(self) -> None:
        """What the scenario needs from the host, else CANNOT RUN (not FAIL)."""
        if self.scenario == "sudo":
            quiet = subprocess.run(["sudo", "-n", "true"], capture_output=True, text=True)
            if quiet.returncode == 0:
                raise CannotRun("sudo asks this user for no password (sudo -n true succeeds)")
        if self.scenario == "ssh":
            try:
                with socket.create_connection(("127.0.0.1", 22), timeout=5):
                    pass
            except OSError as error:
                raise CannotRun(f"an sshd on 127.0.0.1:22 ({error})") from error
        shell = base.login_shell()
        if shell:
            found = subprocess.run(
                [shell, "-lc", "command -v ah"], cwd=self.work, env=self.env(), capture_output=True, text=True
            ).stdout.strip()
            if not found or Path(found).resolve() != Path(self.args.ah).resolve():
                raise CannotRun(f"the agent's login shell ({shell}) finds {found!r}, not this build's ah")

    def run(self) -> None:
        prompt = PROMPT_TEMPLATE.format(command=self.spec["command"])
        launch = self.spawn(
            # --no-sandbox, as real-agent-sudo-handover.py launches Codex: in the
            # sandbox's user namespace root-owned files are not root's, so ssh
            # refuses the host's ssh_config.d and sudo cannot become root.
            "launch", [self.args.ah, "claude", "--no-sandbox", "--non-interactive", prompt]
        )
        self.launch = launch
        started = time.time()
        while self.session_id is None:
            if time.time() - started > 900:
                raise Failed("no session appeared on the server")
            status, body = base.http("GET", f"{self.rest}/api/v1/sessions")
            ids: list[str] = []
            if status == 200:
                try:
                    base.find_ids(json.loads(body), ids)
                except json.JSONDecodeError:
                    pass
            if ids:
                self.session_id = ids[0]
                break
            if launch.poll() is not None:
                raise Failed(f"the launch exited {launch.returncode} before its session appeared")
            time.sleep(0.5)
        log(f"[{self.scenario}] session {self.session_id}")
        self.notes["session_id"] = self.session_id

        taken = None
        while time.time() - started < 900:
            listed = self.ah("agent", "list-background", "--json")
            try:
                listing = json.loads(listed.stdout)
                processes = listing[0].get("processes", []) if listing else []
            except (json.JSONDecodeError, IndexError, AttributeError, KeyError):
                processes = []
            taken = processes[0] if processes else None
            if taken or launch.poll() is not None:
                break
            time.sleep(0.5)
        self.notes["takeover_after_s"] = round(time.time() - started, 1)
        self.notes["taken_over"] = taken
        if taken is None:
            launch.wait(timeout=900)
            self.notes["launch_exit"] = launch.returncode
            return
        command_id = taken["id"]
        log(f"[{self.scenario}] taken over after {self.notes['takeover_after_s']} s: {command_id}")
        snapshot = self.ah("agent", "pty-snapshot", command_id)
        self.notes["pty_snapshot"] = snapshot.stdout
        # Give the agent its turn: it reads the block and may hand the
        # command to a person (recorded, not required).
        deadline = time.time() + 300
        while time.time() < deadline and launch.poll() is None:
            listed = self.ah("agent", "list-background", "--json")
            if "with_person_since_ms" in listed.stdout:
                self.notes["handed_to_person"] = True
                break
            time.sleep(1)
        killed = self.ah("agent", "kill", command_id)
        self.notes["kill"] = killed.returncode
        launch.wait(timeout=900)
        self.notes["launch_exit"] = launch.returncode

    def check(self) -> None:
        results = claude_tool_results(self.home)
        calls = claude_tool_calls(self.home)
        (self.logs / "tool-results.txt").write_text("\n-----\n".join(results))
        self.notes["ask_user_calls"] = [c for c in calls if "ah agent ask-user" in c]
        blocks = [r for r in results if "[AH-ANTI-HALT]" in r]
        if self.args.expect_no_takeover:
            if self.notes.get("taken_over") or blocks:
                raise Failed("a command was taken over although takeover is disabled")
            if not any(self.spec["failure"] in r for r in results):
                raise Failed(f"no tool result shows the prompt failing at once ({self.spec['failure']!r})")
            return
        taken = self.notes.get("taken_over")
        if not taken:
            raise Failed(f"no command was taken over (launch exit {self.notes.get('launch_exit')})")
        command_id = taken["id"]
        if self.spec["prompt"] not in self.notes.get("pty_snapshot", ""):
            raise Failed(f"pty-snapshot does not show {self.spec['prompt']!r}: {self.notes.get('pty_snapshot')!r}")
        if not any(command_id in b and "ASK THE USER" in b for b in blocks):
            raise Failed(f"the agent got no [AH-ANTI-HALT] block with ASK THE USER for {command_id}")
        if not any(self.spec["prompt"] in b for b in blocks):
            raise Failed(f"the block does not quote the prompt {self.spec['prompt']!r}")


def main() -> int:
    target = os.environ.get("CARGO_TARGET_DIR", "target")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--ah", default=str(Path(target) / "debug/ah"))
    parser.add_argument("--claude", default=shutil.which("claude") or "")
    parser.add_argument("--scenario", action="append", choices=sorted(SCENARIOS))
    parser.add_argument("--expect-no-takeover", action="store_true")
    parser.add_argument("--evidence")
    parser.add_argument("--keep", action="store_true", help="keep the scratch roots")
    args = parser.parse_args()
    args.ah = str(Path(args.ah).resolve())
    # The base Run reads these.
    args.codex = ""
    args.expect_no_handover = False
    code = 0
    for scenario in args.scenario or ["sudo", "ssh"]:
        run = ClaudeRun(args, scenario)
        try:
            run.prepare()
            run.start_server()
            run.run()
            run.stop_children()
            run.check()
            log(f"[{scenario}] PASS")
        except CannotRun as error:
            log(f"[{scenario}] CANNOT RUN: {error}")
            code = max(code, 2)
        except (Failed, subprocess.TimeoutExpired) as error:
            log(f"[{scenario}] FAIL: {error}")
            code = max(code, 1) if code != 2 else code
        finally:
            run.stop_children()
            if run.token_copy is not None:
                run.token_copy.unlink(missing_ok=True)
            summary = {k: v for k, v in run.notes.items() if k != "scratch"}
            print(json.dumps(summary, indent=2, default=str), flush=True)
            if args.evidence:
                host_scrub = base.scrubber(run.root, run.real_home, base.proxy_host_names(run.real_home))

                def scrub(text: str) -> str:
                    # Host-key fingerprints name this host's keys.
                    return re.sub(r"SHA256:[A-Za-z0-9+/=]+", "SHA256:<fingerprint>", host_scrub(text))

                out = Path(args.evidence) / scenario
                out.mkdir(parents=True, exist_ok=True)
                (out / "summary.json").write_text(scrub(json.dumps(summary, indent=2, default=str)))
                results = run.logs / "tool-results.txt"
                if results.is_file():
                    (out / "tool-results.txt").write_text(scrub(results.read_text(errors="replace")))
            log(f"[{scenario}] logs: {run.logs}")
            if not args.keep and code == 0:
                shutil.rmtree(run.root, ignore_errors=True)
    return code


if __name__ == "__main__":
    sys.exit(main())
