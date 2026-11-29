# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A stand-in for an agent's terminal UI, for notification_inject_matrix.rs.

It reproduces the parts of the agent's TUI contract that Agent Harbor's TUI
injection (Agent Notification Channel M6) depends on, and records what it
received so the test can assert on the agent's own view of its input:

- it enables bracketed-paste mode (ESC [ ? 2004 h) at start, as the real
  Claude Code 2.1.140..=2.1.300 and Codex 0.154.0..=0.162.1 do;
- it keeps a composer: printable keys and pasted text (newlines inside a
  paste are text) are appended, backspace erases, Ctrl+U and Ctrl+C clear,
  and the submit key (CR) submits the composer;
- a submit while idle starts a turn that lasts FAKE_TUI_TURN_MS (and, while
  the file FAKE_TUI_HOLD_FILE exists, does not end);
- as Claude Code (FAKE_TUI_MODE=claude) it runs the `UserPromptSubmit` hook
  when a turn starts and the `Stop` hook when it ends, read from the settings
  Agent Harbor wrote (`$HOME/.claude/settings.json`, or `--settings`), with a
  JSON payload on stdin; text submitted during a turn is queued for the next
  one (Claude Code holds it until the turn's tool batch returns);
- as Gemini CLI, Qwen Code, Goose, Grok, Copilot CLI, Cursor CLI or
  AntiGravity (FAKE_TUI_MODE=gemini|qwen|goose|grok|copilot|cursor|agy) it
  runs the turn-start and turn-end hooks each agent reads from its own hook
  configuration (`turn_hooks`), in each agent's runner (Copilot's
  `bash --norc --noprofile -c`, Gemini CLI's sanitized environment, and
  AntiGravity's requirement that a hook answers JSON);
- as opencode (FAKE_TUI_MODE=opencode) it loads the plugins in
  `$XDG_CONFIG_HOME/opencode/plugin/` in Node and publishes `session.status`
  busy/idle for the root session at a turn's start and end, and a child
  (sub-agent) session's busy/idle inside the turn;
- as Codex (FAKE_TUI_MODE=codex) text submitted during a turn steers it
  (`turn/steer`) and is recorded as such;
- it answers `--version` with FAKE_TUI_VERSION, and `--help` with a usage text;
- its `ready` event records the command line it was started with.

Every event is one JSON line in FAKE_TUI_LOG.
"""

import json
import os
import select
import subprocess
import sys
import termios
import time
import tty

MODE = os.environ.get("FAKE_TUI_MODE", "claude")
VERSION = os.environ.get("FAKE_TUI_VERSION", "")

# Each agent's `--version` banner, in the shape its Agent Harbor adapter
# parses (`detect_version`).
BANNERS = {
    "claude": "{v} (Claude Code)",
    "codex": "codex-cli {v}",
    "gemini": "{v}",
    "qwen": "{v}",
    "goose": "goose {v}",
    "grok": "grok {v}",
    "copilot": "{v}\nCommit: 5725358",
    "cursor": "cursor-agent version {v}",
    "agy": "agy {v}",
    "opencode": "{v}",
}


def version_banner():
    return BANNERS[MODE].format(v=VERSION)


ARGS = sys.argv[1:]
if ARGS[:1] in (["--version"], ["-v"], ["-V"], ["version"]):
    print(version_banner())
    sys.exit(0)
if "--help" in ARGS or "-h" in ARGS:
    print(f"Usage: {MODE} [OPTIONS] [PROMPT]\n\nOptions:\n  -m, --model <MODEL>\n  -h, --help")
    sys.exit(0)

LOG = os.environ["FAKE_TUI_LOG"]
TURN_MS = int(os.environ.get("FAKE_TUI_TURN_MS", "2500"))
HOLD = os.environ.get("FAKE_TUI_HOLD_FILE")
MAX_SECONDS = float(os.environ.get("FAKE_TUI_MAX_SECONDS", "300"))


def log(event, **fields):
    fields["event"] = event
    fields["ts"] = time.time()
    with open(LOG, "a", encoding="utf-8") as out:
        out.write(json.dumps(fields) + "\n")


def read_json(path):
    try:
        with open(path, encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, ValueError):
        return None


def home(*parts):
    return os.path.join(os.environ.get("HOME", ""), *parts)


def claude_style(documents, name):
    """`{"hooks": {name: [{"hooks": [{"type": "command", "command": …}]}]}}`."""
    commands = []
    for document in documents:
        if not isinstance(document, dict):
            continue
        for group in document.get("hooks", {}).get(name, []):
            for hook in group.get("hooks", []):
                if hook.get("type") == "command" and hook.get("command"):
                    commands.append(hook["command"])
    return commands


def json_files(directory, recursive=False):
    found = []
    for root, _dirs, files in os.walk(directory):
        found.extend(os.path.join(root, f) for f in sorted(files) if f.endswith(".json"))
        if not recursive:
            break
    return [read_json(path) for path in found]


# What each agent runs at a turn's start and end, read from where it reads
# its hooks (cited to each agent in VERIFIED_TUI_INJECTION's evidence):
# a list of (shell argv prefix, command, needs a JSON answer).
def turn_hooks(edge):
    start = edge == "start"
    sh = ["sh", "-c"]
    if MODE == "gemini":
        settings = read_json(home(".gemini", "settings.json")) or {}
        if settings.get("hooksConfig", {}).get("enabled") is False:
            return []
        name = "BeforeAgent" if start else "AfterAgent"
        return [(sh, c, False) for c in claude_style([settings], name)]
    if MODE == "qwen":
        settings = read_json(home(".qwen", "settings.json"))
        names = ["UserPromptSubmit"] if start else ["Stop"]
        return [(sh, c, False) for n in names for c in claude_style([settings], n)]
    if MODE == "goose":
        plugins = home(".agents", "plugins")
        documents = []
        if os.path.isdir(plugins):
            for plugin in sorted(os.listdir(plugins)):
                documents.append(read_json(os.path.join(plugins, plugin, "hooks", "hooks.json")))
        name = "UserPromptSubmit" if start else "Stop"
        return [(sh, c, False) for c in claude_style(documents, name)]
    if MODE == "grok":
        name = "UserPromptSubmit" if start else "Stop"
        return [(sh, c, False) for c in claude_style(json_files(home(".grok", "hooks")), name)]
    if MODE == "copilot":
        copilot_home = os.environ.get("COPILOT_HOME") or home(".copilot")
        name = "userPromptSubmitted" if start else "agentStop"
        commands = []
        for document in json_files(os.path.join(copilot_home, "hooks"), recursive=True):
            for hook in (document or {}).get("hooks", {}).get(name, []):
                if hook.get("type") == "command" and hook.get("bash"):
                    commands.append(hook["bash"])
        return [(["bash", "--norc", "--noprofile", "-c"], c, False) for c in commands]
    if MODE == "cursor":
        document = read_json(home(".cursor", "hooks.json")) or {}
        name = "beforeSubmitPrompt" if start else "stop"
        return [(sh, h["command"], False) for h in document.get("hooks", {}).get(name, [])]
    if MODE == "agy":
        document = read_json(home(".gemini", "config", "hooks.json")) or {}
        name = "PreInvocation" if start else "Stop"
        commands = []
        for hook_set in document.values():
            if isinstance(hook_set, dict) and hook_set.get("enabled", True):
                for hook in hook_set.get(name, []):
                    if hook.get("type") == "command":
                        commands.append(hook["command"])
        return [(sh, c, True) for c in commands]
    if MODE == "claude":
        return [(sh, c, False) for c in hook_commands("UserPromptSubmit" if start else "Stop")]
    return []


def hook_commands(name):
    """The commands of hook event `name` in the settings Agent Harbor wrote."""
    documents = []
    for index, arg in enumerate(ARGS):
        if arg == "--settings" and index + 1 < len(ARGS):
            value = ARGS[index + 1]
            try:
                documents.append(json.loads(value))
            except ValueError:
                try:
                    with open(value, encoding="utf-8") as handle:
                        documents.append(json.load(handle))
                except OSError:
                    pass
    path = os.path.join(os.environ.get("HOME", ""), ".claude", "settings.json")
    try:
        with open(path, encoding="utf-8") as handle:
            documents.append(json.load(handle))
    except (OSError, ValueError):
        pass
    commands = []
    for document in documents:
        for group in document.get("hooks", {}).get(name, []):
            for hook in group.get("hooks", []):
                if hook.get("type") == "command" and hook.get("command"):
                    commands.append(hook["command"])
    return commands


OPENCODE_HOST = r"""
import { pathToFileURL } from "node:url"
import { copyFileSync } from "node:fs"
import { createInterface } from "node:readline"
const [source, copy] = process.argv.slice(2)
copyFileSync(source, copy)
const plugin = (await import(pathToFileURL(copy).href)).default
const client = { session: { get: async ({ path }) => ({ data: path.id === "child" ? { parentID: "root" } : {} }) } }
const hooks = await plugin({ client })
for await (const line of createInterface({ input: process.stdin })) {
  const [sessionID, type] = line.trim().split(" ")
  await hooks.event({ event: { type: "session.status", properties: { sessionID, status: { type } } } })
  console.log("ok")
}
"""

OPENCODE = None


def opencode_status(session_id, status):
    """Publish `session.status` on opencode's plugin bus: every plugin in
    `$XDG_CONFIG_HOME/opencode/plugin/` gets it, as opencode delivers it."""
    global OPENCODE
    if OPENCODE is None:
        config = os.environ.get("XDG_CONFIG_HOME") or home(".config")
        directory = os.path.join(config, "opencode", "plugin")
        plugins = sorted(
            os.path.join(directory, f) for f in os.listdir(directory)
            if f.endswith(".js")
        ) if os.path.isdir(directory) else []
        if not plugins:
            log("hook_missing", name="session.status")
            OPENCODE = []
            return
        OPENCODE = []
        for index, plugin in enumerate(plugins):
            host = os.path.join(os.path.dirname(LOG), f"opencode-host-{os.getpid()}.mjs")
            with open(host, "w", encoding="utf-8") as out:
                out.write(OPENCODE_HOST)
            copy = os.path.join(os.path.dirname(LOG), f"plugin-{os.getpid()}-{index}.mjs")
            OPENCODE.append(subprocess.Popen(
                ["node", host, plugin, copy],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            ))
    for host in OPENCODE:
        host.stdin.write(f"{session_id} {status}\n")
        host.stdin.flush()
        host.stdout.readline()
        log("hook", name=f"session.status {session_id} {status}", status=0, stderr="")


def run_hooks(name):
    edge = "start" if name in ("UserPromptSubmit", "start") else "end"
    if MODE == "codex":
        return
    if MODE == "opencode":
        opencode_status("root", "busy" if edge == "start" else "idle")
        if OPENCODE:
            log("hook", name=name, status=0, stderr="")
        return
    payload = json.dumps({"hook_event_name": name, "session_id": "fake", "cwd": os.getcwd()})
    hooks = turn_hooks(edge)
    if not hooks:
        log("hook_missing", name=name)
    environment = None
    if MODE == "gemini":
        # Gemini CLI runs hooks in a sanitized environment in which only
        # `GEMINI_CLI_`-prefixed variables (and the basics) survive.
        environment = {
            key: value
            for key, value in os.environ.items()
            if key.startswith("GEMINI_CLI_") or key in ("PATH", "HOME", "TMPDIR", "LANG")
        }
    for argv, command, needs_json in hooks:
        try:
            run = subprocess.run(
                argv + [command],
                env=environment,
                input=payload,
                capture_output=True,
                text=True,
                timeout=20,
            )
            status = run.returncode
            if needs_json:
                try:
                    json.loads(run.stdout)
                except ValueError:
                    status = f"not json: {run.stdout[:80]!r}"
            log("hook", name=name, status=status, stderr=run.stderr[-400:])
        except subprocess.TimeoutExpired:
            log("hook", name=name, status="timeout")


class Agent:
    def __init__(self):
        self.composer = ""
        self.turn_active = False
        self.turn_started = 0.0
        self.queued = []
        self.pending = b""
        self.in_paste = False

    def render(self):
        status = "working" if self.turn_active else "idle"
        shown = self.composer.replace("\n", "⏎")
        sys.stdout.write(
            f"\x1b[2J\x1b[Hfake {MODE} {VERSION}\r\nstatus: {status}\r\n> {shown}"
        )
        sys.stdout.flush()

    def set_composer(self, text):
        if text != self.composer:
            self.composer = text
            log("composer", text=text)

    def submit(self):
        text = self.composer
        self.set_composer("")
        if not text.strip():
            return
        if self.turn_active:
            if MODE == "codex":
                log("submitted", text=text, during_turn=True, steer=True)
            else:
                log("submitted", text=text, during_turn=True, steer=False)
                self.queued.append(text)
        else:
            log("submitted", text=text, during_turn=False, steer=False)
            self.start_turn()

    def start_turn(self):
        self.turn_active = True
        self.turn_started = time.time()
        log("turn_started")
        run_hooks("UserPromptSubmit")
        if MODE == "opencode":
            # A sub-agent's child session finishes inside the turn: its idle
            # is not the root session's turn end.
            opencode_status("child", "busy")
            opencode_status("child", "idle")

    def end_turn(self):
        self.turn_active = False
        log("turn_ended")
        run_hooks("Stop")
        if self.queued:
            text = self.queued.pop(0)
            log("dequeued", text=text)
            self.start_turn()

    def feed(self, data):
        """Apply input bytes; returns False when the agent should exit."""
        buffer = self.pending + data
        self.pending = b""
        index = 0
        text = self.composer
        while index < len(buffer):
            if self.in_paste:
                end = buffer.find(b"\x1b[201~", index)
                if end < 0:
                    # Keep a possible partial end marker for the next chunk.
                    keep = 0
                    for size in range(1, 6):
                        if b"\x1b[201~".startswith(buffer[len(buffer) - size:]):
                            keep = size
                    chunk = buffer[index:len(buffer) - keep]
                    text += chunk.decode("utf-8", "replace").replace("\r", "\n")
                    self.pending = buffer[len(buffer) - keep:]
                    break
                text += buffer[index:end].decode("utf-8", "replace").replace("\r", "\n")
                index = end + len(b"\x1b[201~")
                self.in_paste = False
                log("paste_received", length=len(text))
                continue
            byte = buffer[index]
            if byte == 0x1B:
                rest = buffer[index:]
                if rest.startswith(b"\x1b[200~"):
                    self.in_paste = True
                    index += len(b"\x1b[200~")
                    continue
                if len(rest) < 6 and b"\x1b[200~".startswith(rest):
                    self.pending = rest
                    break
                # Any other escape sequence: skip ESC [ ... final, or ESC x.
                if rest[1:2] == b"[":
                    end = index + 2
                    while end < len(buffer) and not 0x40 <= buffer[end] <= 0x7E:
                        end += 1
                    index = end + 1
                else:
                    index += 2
                continue
            if byte in (0x0D, 0x0A):
                self.set_composer(text)
                self.submit()
                text = self.composer
            elif byte in (0x7F, 0x08):
                text = text[:-1]
            elif byte in (0x15, 0x03):
                text = ""
            elif byte == 0x04:
                return False
            elif byte >= 0x20:
                # Decode one UTF-8 character.
                width = 1
                if byte >= 0xF0:
                    width = 4
                elif byte >= 0xE0:
                    width = 3
                elif byte >= 0xC0:
                    width = 2
                text += buffer[index:index + width].decode("utf-8", "replace")
                index += width
                continue
            index += 1
        self.set_composer(text)
        return True


def main():
    fd = sys.stdin.fileno()
    saved = termios.tcgetattr(fd)
    tty.setraw(fd)
    agent = Agent()
    started = time.time()
    try:
        sys.stdout.write("\x1b[?2004h")
        agent.render()
        # The command line, for the session-prompt cells: Claude Code takes its
        # system prompt as `--append-system-prompt <text>`, Codex its first
        # user turn as the last argument.
        log("ready", mode=MODE, version=VERSION, args=ARGS)
        while time.time() - started < MAX_SECONDS:
            readable, _, _ = select.select([fd], [], [], 0.05)
            if readable:
                data = os.read(fd, 65536)
                if not data or not agent.feed(data):
                    break
                agent.render()
            if (
                agent.turn_active
                and (time.time() - agent.turn_started) * 1000 >= TURN_MS
                and not (HOLD and os.path.exists(HOLD))
            ):
                agent.end_turn()
                agent.render()
    finally:
        log("exit")
        termios.tcsetattr(fd, termios.TCSADRAIN, saved)


main()
