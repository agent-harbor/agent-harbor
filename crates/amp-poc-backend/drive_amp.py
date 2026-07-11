#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Drive real amp under a PTY against the POC backend, capture output."""
import os, sys, pty, select, time, subprocess

AMP = os.environ.get("AMP_BIN")
AMP_URL = os.environ.get("AMP_URL", "http://127.0.0.1:8790")
PROMPT = os.environ.get("AMP_PROMPT", "Please create a marker by running a shell command.")
DURATION = float(os.environ.get("AMP_DRIVE_SECS", "25"))
OUTFILE = os.environ.get("AMP_CAP", "/tmp/amp-poc/amp.cap")

env = dict(os.environ)
env["AMP_URL"] = AMP_URL
env["AMP_API_KEY"] = "poc-fake-key"
env["TERM"] = "xterm-256color"
env["AMP_LOG_LEVEL"] = "debug"
env["AMP_LOG_FILE"] = "/tmp/amp-poc/amp-internal.log"
env.setdefault("HOME", "/tmp/amp-poc/home")
env.setdefault("AMP_HOME", "/tmp/amp-poc/home/.amp")
os.makedirs(env["HOME"], exist_ok=True)

# Settings file disabling the first-run welcome splash + pointing at POC.
import json
settings_path = "/tmp/amp-poc/amp-settings.json"
with open(settings_path, "w") as sf:
    # amp runs tools "without asking for confirmation" by DEFAULT. To make the
    # native "Approval Required" dialog render we must add a permission rule
    # that resolves the Bash tool to action:"ask" (schema:
    # {tool, matches?, action:"allow"|"reject"|"ask"|"delegate", context?}).
    json.dump({
        "amp.url": AMP_URL,
        "amp.showWelcome": False,
        "amp.permissions": [{"tool": "Bash", "action": "ask"}],
    }, sf)

pid, fd = pty.fork()
if pid == 0:
    # child
    os.execvpe(AMP, [AMP, "--no-ide", "--no-notifications",
                     "--settings-file", settings_path], env)
    os._exit(127)

cap = open(OUTFILE, "wb")
start = time.time()
dismissed_welcome = False
sent_prompt = False
sent_enter = False
answered = False
sent_prompt_at = 999
buf = b""
while time.time() - start < DURATION:
    r, _, _ = select.select([fd], [], [], 0.3)
    if fd in r:
        try:
            data = os.read(fd, 65536)
        except OSError:
            break
        if not data:
            break
        cap.write(data); cap.flush()
        buf += data
        sys.stdout.buffer.write(data); sys.stdout.buffer.flush()
    now = time.time() - start
    text = buf.decode("utf-8", "replace")
    still_welcome = ("Space to continue" in text[-4000:]) or ("Welcome to Amp" in text[-4000:])
    # Spam Space until the welcome animation settles and dismisses.
    if not dismissed_welcome:
        if now > 2 and int(now * 2) % 1 == 0:
            os.write(fd, b" ")
        if now > 12 and not still_welcome:
            dismissed_welcome = True
            cap.write(b"\n[[DROVE: welcome dismissed]]\n")
        if now > 16:  # give up waiting, proceed anyway
            dismissed_welcome = True
            cap.write(b"\n[[DROVE: welcome timeout, proceeding]]\n")
    # Type the prompt after welcome dismissed
    if dismissed_welcome and not sent_prompt:
        time.sleep(0.5)
        os.write(fd, PROMPT.encode())
        sent_prompt = True
        sent_prompt_at = now
    elif sent_prompt and not sent_enter and now > sent_prompt_at + 1.0:
        os.write(fd, b"\r")
        sent_enter = True
    # When the Approval Required dialog appears, choose "Allow Once" (Enter on first item)
    text = buf.decode("utf-8", "replace")
    if not answered and "Approval Required" in text and now > 7:
        time.sleep(0.5)
        os.write(fd, b"\r")  # first option = Allow Once
        answered = True
        cap.write(b"\n[[DROVE: pressed Enter for Allow Once]]\n")

cap.close()
try:
    os.write(fd, b"\x03")  # ctrl-c
    time.sleep(0.3)
    os.kill(pid, 9)
except Exception:
    pass
print("\n[drive_amp done] answered=%s" % answered)
