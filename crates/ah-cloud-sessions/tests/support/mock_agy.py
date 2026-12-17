#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A stand-in for `agy --remote-agent`, for the Antigravity tests of
ah-cloud-sessions (CENV-M8).

It is a TUI run in a real pty by the driver under test, and implements the
screens of `crates/ah-cloud-sessions/src/antigravity/screen.rs`: the ones Track G
captured on agy 1.5.30-1.5.32 (2026-12-16), and the assumed ones that module
marks. Its "cloud" is a JSON state file shared by every instance
(`AGY_MOCK_STATE`, guarded by `fcntl.flock`), so it reproduces the observed
quirk that matters most: **every instance shares one current project**, read
afresh whenever a screen is drawn or a prompt is submitted.

A conversation's VM is simulated on the conversation's second look (a
`--conversation=<id>` attach, `work_polls` in the state): it clones the
repository from `git_base`, commits a file that records the prompt and the
SHA-256 of the project's setup script, and pushes the branch the prompt names.

Knobs in the state file: signed_in, github_connected, installed_owners,
env_time_exhausted, show_conversation_id, work_polls, submit_delay, git_base,
available_repos. Every action is appended to `events`.
"""

import fcntl
import hashlib
import json
import os
import re
import select
import subprocess
import sys
import tempfile
import termios
import time
import tty
import uuid

STATE = os.environ["AGY_MOCK_STATE"]
RULE = "─" * 60


def locked(fn):
    with open(STATE + ".lock", "a+") as lk:
        fcntl.flock(lk, fcntl.LOCK_EX)
        try:
            with open(STATE) as f:
                state = json.load(f)
            result = fn(state)
            tmp = STATE + ".tmp"
            with open(tmp, "w") as f:
                json.dump(state, f, indent=1)
            os.replace(tmp, STATE)
            return result
        finally:
            fcntl.flock(lk, fcntl.LOCK_UN)


def read_state():
    return locked(lambda s: json.loads(json.dumps(s)))


def event(*fields):
    locked(lambda s: s.setdefault("events", []).append([os.getpid(), *fields]))


def out(text):
    sys.stdout.write(text.replace("\n", "\r\n"))
    sys.stdout.flush()


def footer(running=False, tasks=0):
    st = read_state()
    left = "esc to cancel" if running else "? for shortcuts"
    return (
        f"\n{RULE}\n> \n{RULE}\n{left}            remote · {st['current_project']} · "
        f"Gemini 4 Neon · high · {tasks} task(s) · /tasks\n"
    )


def draw(body, running=False, tasks=0):
    # A clear screen and home, as a TUI redraw does.
    out("\x1b[2J\x1b[H" + body + footer(running, tasks))


class Keys:
    """Raw key reader: arrows, escape, bracketed paste, alt+m, ctrl keys."""

    def __init__(self):
        self.fd = sys.stdin.fileno()
        self.saved = termios.tcgetattr(self.fd)
        self.ctrl_c = 0
        tty.setraw(self.fd)

    def restore(self):
        termios.tcsetattr(self.fd, termios.TCSADRAIN, self.saved)

    def raw(self):
        tty.setraw(self.fd)

    def byte(self, timeout=None):
        r, _, _ = select.select([self.fd], [], [], timeout)
        if not r:
            return None
        b = os.read(self.fd, 1)
        if not b:
            sys.exit(0)
        return b

    def next(self):
        b = self.byte()
        # ctrl+c twice leaves agy from any view (EXIT_KEYS).
        self.ctrl_c = self.ctrl_c + 1 if b == b"\x03" else 0
        if self.ctrl_c >= 2:
            self.restore()
            sys.exit(0)
        if b != b"\x1b":
            return b.decode("utf-8", "replace")
        n = self.byte(0.05)
        if n is None:
            return "ESC"
        if n == b"m":
            return "ALT_M"
        if n == b"[":
            seq = b""
            while True:
                c = self.byte(0.2)
                if c is None:
                    break
                seq += c
                if 0x40 <= c[0] <= 0x7E:
                    break
            if seq == b"B":
                return "DOWN"
            if seq == b"C":
                return "RIGHT"
            if seq == b"200~":
                data = b""
                while not data.endswith(b"\x1b[201~"):
                    c = self.byte(2)
                    if c is None:
                        break
                    data += c
                return ("PASTE", data[: -len(b"\x1b[201~")].decode("utf-8", "replace"))
            return "CSI" + seq.decode()
        # ESC then another key within the escape timeout is an alt chord,
        # as a terminal reads it: the key is not typed.
        return "ALT_" + n.decode("utf-8", "replace")


def sign_in_screen():
    out(
        "     ▄▀▀▄\n Welcome to the Antigravity CLI. You are currently not signed in.\n"
        " Select login method:\n > 1. Google OAuth\n   2. Use a Google Cloud project\n"
    )
    while True:
        time.sleep(1)


def start_screen(keys):
    out("\x1b[2J\x1b[H   ▄▀▀▄\n  Antigravity CLI · remote agents\n  Press enter to continue\n")
    while keys.next() != "\r":
        pass


# ---------------------------------------------------------------- projects


def project_list(keys):
    """The /projects list. Answers when it is left."""
    sel = 0
    while True:
        st = read_state()
        names = sorted(st["projects"])
        rows = ["+ New project..."] + names
        sel = min(sel, len(rows) - 1)
        body = "Projects\n"
        for i, row in enumerate(rows):
            mark = ">" if i == sel else " "
            if i == 0:
                body += f"{mark} {row}\n"
            else:
                cur = "  current" if row == st["current_project"] else ""
                body += f"{mark} ● {row}{cur}\n"
        body += "Keyboard: ↑/↓ Navigate · enter Open · esc Back\n"
        draw(body)
        k = keys.next()
        if k == "DOWN":
            sel = min(sel + 1, len(rows) - 1)
        elif k == "ESC":
            return
        elif k == "\r":
            if sel == 0:
                project_form(keys, None)
            else:
                actions(keys, rows[sel])


def actions(keys, name):
    sel = 0
    items = ["Switch to project", "Edit"]
    while True:
        body = f"Projects › {name}\n" + "".join(
            f"{'>' if i == sel else ' '} {it}\n" for i, it in enumerate(items)
        )
        draw(body)
        k = keys.next()
        if k == "DOWN":
            sel = min(sel + 1, 1)
        elif k == "ESC":
            return
        elif k == "\r":
            if sel == 0:
                draw(f"Switch to project {name}?\nKeyboard: y Switch  n Cancel\n")
                if keys.next() == "y":
                    locked(lambda s: s.__setitem__("current_project", name))
                    event("switch", name)
                    draw("")
                    raise LeaveView()
                return
            project_form(keys, name)
            return


class LeaveView(Exception):
    pass


def project_form(keys, existing):
    st = read_state()
    if existing is None:
        name = os.path.basename(os.getcwd())
        repos = []
        script = ""
    else:
        name = existing
        repos = list(st["projects"][existing]["repos"])
        script = st["projects"][existing]["setup_script"]
    tab = 0
    csel = 0
    while True:
        st = read_state()
        shown = [r for r in st["available_repos"] if r.split("/")[0] in st["installed_owners"]]
        head = f"Projects › {'New Project' if existing is None else name}\nName    Connections    Setup Script\n"
        if tab == 0:
            body = head + f"> Project Name *\n    └─ {name}\nKeyboard: → Next  ctrl+s Create  esc Cancel\n"
        elif tab == 1:
            gh = "● Connected" if st["github_connected"] else "○ Not connected"
            items = ["▸ Google Drive ○ Not connected", f"▾ GitHub {gh}"]
            if st["github_connected"]:
                items += [f"[{'x' if r in repos else ' '}] {r}" for r in shown]
            csel = min(csel, len(items) - 1)
            body = head + "Type to filter resources...\n" + "".join(
                f"{'>' if i == csel else ' '} {it}\n" for i, it in enumerate(items)
            )
        else:
            body = head + "Bash script run after cloning repositories (or configure with /env-setup).\n"
            if script:
                body += "".join(f"│ {l}\n" for l in script.splitlines()[:3])
                body += "> Edit in editor...\n  Clear script\n"
            else:
                body += "No setup script configured (e.g. npm ci && npm run build).\n> Open in editor...\n"
            body += "Keyboard: enter Open Editor  ctrl+s Create  ← Back  esc Cancel\n"
        draw(body)
        k = keys.next()
        if k == "ESC":
            return
        if k == "RIGHT":
            tab = min(tab + 1, 2)
        elif k == "\x13":
            locked(
                lambda s: s["projects"].__setitem__(
                    name, {"repos": repos, "setup_script": script}
                )
            )
            event("saved", name, hashlib.sha256(script.encode()).hexdigest(), repos)
            return
        elif tab == 0 and existing is None:
            if k == "\x7f":
                name = name[:-1]
            elif isinstance(k, str) and len(k) == 1 and k.isprintable():
                name += k
        elif tab == 1:
            if k == "DOWN":
                csel += 1
            elif k == " " and csel >= 2:
                repo = shown[csel - 2]
                repos = [r for r in repos if r != repo] if repo in repos else repos + [repo]
        elif tab == 2 and k == "\r":
            with tempfile.NamedTemporaryFile("w", suffix=".sh", delete=False) as f:
                f.write(script)
                path = f.name
            keys.restore()
            subprocess.run([os.environ.get("VISUAL") or os.environ["EDITOR"], path], check=False)
            keys.raw()
            with open(path) as f:
                script = f.read()
            os.unlink(path)


# ---------------------------------------------------------------- conversations


def submit(prompt):
    st = read_state()
    time.sleep(st.get("submit_delay", 0))
    st = read_state()  # the current project as it is now
    project = st["current_project"]
    proj = st["projects"].get(project, {"repos": []})
    if st.get("env_time_exhausted"):
        draw("You've used today's allowance of remote agent environment time.\n")
        return
    missing = [r for r in proj["repos"] if r.split("/")[0] not in st["installed_owners"]]
    if missing or not st["github_connected"]:
        org = missing[0].split("/")[0] if missing else "github"
        draw(
            f"Connect GitHub for organization {org}:\n"
            "https://accounts.google.com/AccountChooser?continue=https://antigravity.google.com/&connect=github\n"
        )
        return
    cid = str(uuid.uuid4())
    locked(
        lambda s: s.setdefault("conversations", {}).__setitem__(
            cid, {"project": project, "prompt": prompt, "polls": 0, "pushed": None}
        )
    )
    event("conversation", cid, project)
    conv_dir = os.path.join(os.environ["HOME"], ".gemini", "antigravity-cli", "conversations")
    os.makedirs(conv_dir, exist_ok=True)
    open(os.path.join(conv_dir, cid + ".pb"), "w").close()
    body = f"▸ {prompt.splitlines()[0][:60]}\nRemote conversation started in a cloud VM.\n"
    if st.get("show_conversation_id", True):
        body += f"Resume with: agy --remote-agent --conversation={cid}\n"
    draw(body + "● [00:00:01] cloning repositories ... running\n", running=True, tasks=1)


def vm_work(cid, conv, st):
    m = re.search(r"branch named `([^`]+)` in the repository `([^`]+)`", conv["prompt"])
    if not m:
        return None
    branch, repo = m.group(1), m.group(2)
    script = st["projects"].get(conv["project"], {}).get("setup_script", "")
    with tempfile.TemporaryDirectory() as d:
        url = st["git_base"] + repo + ".git"
        env = dict(os.environ, GIT_TERMINAL_PROMPT="0")
        run = lambda *a: subprocess.run(a, cwd=d, env=env, check=True, capture_output=True)
        run("git", "clone", "-q", url, "w")
        w = os.path.join(d, "w")
        run("git", "-C", w, "checkout", "-q", "-b", branch)
        with open(os.path.join(w, "ANTIGRAVITY_TASK.md"), "w") as f:
            f.write(f"conversation: {cid}\nproject: {conv['project']}\n")
            f.write(f"setup-script-sha256: {hashlib.sha256(script.encode()).hexdigest()}\n")
            f.write(f"prompt:\n{conv['prompt']}\n")
        run("git", "-C", w, "add", "ANTIGRAVITY_TASK.md")
        run("git", "-C", w, "-c", "user.name=agy-vm", "-c", "user.email=vm@example.invalid",
            "commit", "-q", "-m", "antigravity: the task's change")
        run("git", "-C", w, "push", "-q", "origin", f"HEAD:refs/heads/{branch}")
    return branch


def attach(keys, cid):
    def bump(s):
        c = s["conversations"][cid]
        c["polls"] += 1
        # Opening a conversation makes its project current (assumed).
        s["current_project"] = c["project"]
        return json.loads(json.dumps(c))

    st = read_state()
    if cid not in st.get("conversations", {}):
        draw(f"Conversation {cid} not found.\n")
        return
    if st.get("env_time_exhausted"):
        draw("You've used today's allowance of remote agent environment time.\n")
        return
    conv = locked(bump)
    event("attach", cid, conv["polls"])
    if conv["polls"] < st.get("work_polls", 2):
        draw(f"▸ {conv['prompt'].splitlines()[0][:60]}\n● [00:01:10] just test ... running\n",
             running=True, tasks=1)
    else:
        if not conv["pushed"]:
            branch = vm_work(cid, conv, st)
            locked(lambda s: s["conversations"][cid].__setitem__("pushed", branch))
            event("pushed", cid, branch)
        draw(f"▸ {conv['prompt'].splitlines()[0][:60]}\nDone. Pushed the branch.\n")


# ---------------------------------------------------------------- main


def main():
    args = sys.argv[1:]
    if "--remote-agent" not in args:
        print("mock agy supports only --remote-agent", file=sys.stderr)
        return 2
    cid = None
    for a in args:
        if a.startswith("--conversation="):
            cid = a.split("=", 1)[1]
    event("start", args)
    keys = Keys()
    try:
        st = read_state()
        if not st["signed_in"]:
            sign_in_screen()
        start_screen(keys)
        if cid:
            attach(keys, cid)
        else:
            draw("")
        buf = ""
        while True:
            k = keys.next()
            if isinstance(k, tuple):
                buf += k[1]
            elif k == "ESC":
                buf = ""
            elif k == "ALT_M":
                event("sent_now", cid)
                draw("Sent.\n")
            elif k == "\r":
                if buf == "/projects":
                    buf = ""
                    try:
                        project_list(keys)
                    except LeaveView:
                        pass
                    draw("")
                elif buf.strip():
                    text, buf = buf, ""
                    if cid:
                        event("message", cid, text)
                        draw(f"▸ {text[:60]}... (alt+m to send immediately)\n", running=True, tasks=1)
                    else:
                        submit(text)
            elif isinstance(k, str) and len(k) == 1 and k.isprintable():
                buf += k
    finally:
        keys.restore()


if __name__ == "__main__":
    sys.exit(main())
