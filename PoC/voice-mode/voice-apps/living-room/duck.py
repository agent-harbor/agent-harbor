#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The watched ducking session: lower what plays, say a line, restore.

The operator approved the design on 2026-11-29 (voice-apps answers "duck",
relayed by voice-mgr):
- Kodi on screen: the line plays on the Pi; Kodi is paused and resumed.
- Anything else on screen: the receiver is ducked (a volume ramp, or Mute
  Level -20 dB with mute) and the line plays on a small powered speaker on the
  RØDE NT-USB Mini's headphone jack. The receiver's input is never switched.
The watched test runs only while he is in the room and says "go", one step per
subcommand, from ~/.local/state/voice-mgr/voice-apps-duck-runbook.md. "Stop"
is `restore`.

Rules this tool keeps:
- **Never louder than the start.** `state --save` records the receiver's
  volume (MVL) and mute (AMT). Every volume this tool writes is clamped to at
  most the saved volume, and `restore` writes the saved volume and mute back.
- **Inputs and zones are never touched.** No SLI, SLZ, SL3 or zone volume is
  ever sent; Zone 2 and Zone 3 are read and logged only.
- **Settings are the operator's.** The receiver's Mute Level is changed by
  him with the remote; this tool only sends mute on and off.
- **Sound plays only in the watched session.** `line` plays one WAV of at
  most 10 s on the Pi's RØDE output, on his word. Nothing else plays sound.
- **Kodi** is reached through its web server with the password from the
  dev-credentials file `kodi-web.json` (set `agent-harbor-voice`), which is
  never printed or logged.
- Device addresses are flags: the repository names no home device.

Protocols:
- Onkyo eISCP over TCP 60128 (https://github.com/owagner/onkyo-eiscp); the
  ISCP spec asks for at least 50 ms between commands (ISCP v1.15 § 2.1).
  MVL is two hex digits; on 0.5 dB-step models one raw step is 0.5 dB, which
  `vol-scale` checks against the front display before any ramp.
- Kodi JSON-RPC over HTTP POST /jsonrpc with basic auth
  (https://kodi.wiki/view/JSON-RPC_API).
- ALSA `aplay` on the Pi, device plughw:CARD=Mini (the RØDE's playback side,
  listed by `aplay -l` on 2026-11-28).

No mocks: this tool only talks to the real devices, in the watched session;
`--dry-run` prints what a step would send instead.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import socket
import struct
import subprocess
import sys
import time
import urllib.request
import wave
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from d23 import _iscp_packet, eiscp  # noqa: E402  (the same eISCP framing as D23)

LOG_DIR = Path.home() / ".cache" / "agent-harbor" / "voice-poc" / "voice-apps" / "duck"
PI_DIR = "/home/osmc/agent-harbor-duck"
PI_DEVICE = "plughw:CARD=Mini,DEV=0"
LINE_MAX_SECS = 10.0
STEP_GAP_S = 0.08          # between volume writes: above the spec's 50 ms floor
MAX_DUCK_DB = 30.0


def log(event: str, **fields) -> None:
    """Append one JSON line to today's session log; never called with a secret."""
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    rec = {"t": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "event": event, **fields}
    with open(LOG_DIR / f"{time.strftime('%Y-%m-%d')}.jsonl", "a") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
    print(json.dumps(rec, ensure_ascii=False))


# --- the receiver ------------------------------------------------------------------

def receiver_read(host: str) -> dict:
    """Power, input, volume and mute of the main zone, and Zone 2/3 for the log."""
    st = {}
    for m in eiscp(host, ["PWRQSTN", "SLIQSTN", "MVLQSTN", "AMTQSTN",
                          "ZPWQSTN", "SLZQSTN", "PW3QSTN", "SL3QSTN"], wait=0.15):
        st[m[:3]] = m[3:].strip("\x1a\r\n ")   # the receiver ends each reply with EOF (0x1A)
    return st


def mvl_raw(st: dict) -> int:
    return int(st["MVL"], 16)


class Receiver:
    """One eISCP connection for a ramp: each write waits for the receiver's
    MVL echo (or 0.5 s) and then the gap, so writes never crowd it."""

    def __init__(self, host: str):
        self.s = socket.create_connection((host, 60128), timeout=4)
        self.s.settimeout(0.5)

    def set_mvl(self, raw: int) -> str | None:
        self.s.sendall(_iscp_packet(f"MVL{raw:02X}"))
        echo, deadline, buf = None, time.time() + 0.5, b""
        while time.time() < deadline and echo is None:
            try:
                buf += self.s.recv(4096)
            except socket.timeout:
                break
            while (j := buf.find(b"ISCP")) != -1 and j + 16 <= len(buf):
                hs, ds = struct.unpack(">II", buf[j + 4:j + 12])
                if len(buf) < j + hs + ds:
                    break
                msg = buf[j + hs:j + hs + ds].decode(errors="replace").strip("\x1a\r\n ").lstrip("!1")
                buf = buf[j + hs + ds:]
                if msg.startswith("MVL"):
                    echo = msg
        time.sleep(STEP_GAP_S)
        return echo

    def close(self) -> None:
        self.s.close()


def ramp(host: str, start: int, end: int, secs: float, ceiling: int) -> dict:
    """Write MVL from start to end in single raw steps spread over secs,
    clamped to the ceiling (the saved volume) so nothing gets louder."""
    end = min(end, ceiling)
    steps = abs(end - start)
    if steps == 0:
        return {"steps": 0}
    gap = max(0.0, secs / steps - STEP_GAP_S)
    direction = 1 if end > start else -1
    r, echoes, t0 = Receiver(host), 0, time.time()
    try:
        for v in range(start + direction, end + direction, direction):
            if r.set_mvl(min(v, ceiling)):
                echoes += 1
            time.sleep(gap)
    finally:
        r.close()
    return {"from": f"{start:02X}", "to": f"{end:02X}", "steps": steps,
            "echoes": echoes, "secs": round(time.time() - t0, 2)}


# --- Kodi over HTTP ------------------------------------------------------------------

def kodi_creds() -> dict:
    base = os.environ.get("AGENT_HARBOR_VOICE_CREDENTIALS_DIR") or str(
        Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
        / "metacraft" / "dev-credentials" / "agent-harbor-voice")
    return json.loads((Path(base) / "kodi-web.json").read_text())


def kodi(method: str, params: dict | None = None) -> dict:
    c = kodi_creds()
    req = urllib.request.Request(
        f"http://{c['host']}:{c['port']}/jsonrpc",
        data=json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}).encode(),
        headers={"Content-Type": "application/json",
                 "Authorization": "Basic " + base64.b64encode(f"{c['username']}:{c['password']}".encode()).decode()})
    with urllib.request.urlopen(req, timeout=5) as resp:
        return json.loads(resp.read())


def kodi_playing() -> list[dict]:
    """Active players with their speed (1 = playing, 0 = paused)."""
    out = []
    for p in kodi("Player.GetActivePlayers").get("result", []):
        sp = kodi("Player.GetProperties", {"playerid": p["playerid"], "properties": ["speed"]})
        out.append({"playerid": p["playerid"], "type": p.get("type"),
                    "speed": sp.get("result", {}).get("speed")})
    return out


def kodi_set_paused(paused: bool) -> list:
    """Pause (or resume) every player whose state differs; returns the replies."""
    want_speed = 0 if paused else 1
    return [kodi("Player.PlayPause", {"playerid": p["playerid"], "play": not paused}).get("result")
            for p in kodi_playing() if p["speed"] != want_speed]


# --- the line on the Pi ------------------------------------------------------------------

def ssh_base(a) -> list[str]:
    return ["ssh", "-o", "ControlPath=none", "-o", f"UserKnownHostsFile={a.known_hosts}",
            "-J", a.jump, a.pi]


def put_line(a, wav: Path) -> str:
    with wave.open(str(wav)) as w:
        secs = w.getnframes() / w.getframerate()
    if secs > LINE_MAX_SECS:
        raise SystemExit(f"the line is {secs:.1f} s; at most {LINE_MAX_SECS:.0f} s")
    subprocess.run(ssh_base(a) + [f"mkdir -p {PI_DIR}"], check=True)
    subprocess.run(["scp", "-q", "-o", "ControlPath=none", "-o", f"UserKnownHostsFile={a.known_hosts}",
                    "-J", a.jump, str(wav), f"{a.pi}:{PI_DIR}/line.wav"], check=True)
    return f"{secs:.1f}"


def play_line(a) -> dict:
    t0 = time.time()
    p = subprocess.run(ssh_base(a) + [f"aplay -q -D {PI_DEVICE} {PI_DIR}/line.wav"],
                       capture_output=True, text=True, timeout=LINE_MAX_SECS + 20)
    return {"rc": p.returncode, "secs": round(time.time() - t0, 2), "stderr": p.stderr.strip()[-200:]}


# --- the session ----------------------------------------------------------------------------

def saved(name: str) -> dict:
    return json.loads((LOG_DIR / f"snapshot-{name}.json").read_text())


def db_to_raw(db: float, raw_per_db: int) -> int:
    if not 0 < db <= MAX_DUCK_DB:
        raise SystemExit(f"a duck is between 0 and {MAX_DUCK_DB:.0f} dB")
    return round(db * raw_per_db)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--receiver", required=True)
    ap.add_argument("--pi", required=True, help="ssh target, e.g. osmc@<address>")
    ap.add_argument("--jump", required=True, help="ssh jump host that reaches the Pi")
    ap.add_argument("--known-hosts", required=True, help="known_hosts file holding the Pi's key")
    ap.add_argument("--raw-per-db", type=int, default=2,
                    help="MVL raw steps per dB; 2 until vol-scale shows otherwise")
    ap.add_argument("--dry-run", action="store_true")
    sub = ap.add_subparsers(dest="step", required=True)
    p = sub.add_parser("state"); p.add_argument("--save")
    sub.add_parser("vol-scale")
    p = sub.add_parser("ramp-down"); p.add_argument("name"); p.add_argument("--db", type=float, default=10); p.add_argument("--secs", type=float, default=2)
    p = sub.add_parser("ramp-up"); p.add_argument("name"); p.add_argument("--secs", type=float, default=2)
    p = sub.add_parser("mute"); p.add_argument("on_off", choices=["on", "off"])
    p = sub.add_parser("put-line"); p.add_argument("wav", type=Path)
    sub.add_parser("line")
    p = sub.add_parser("duck-line"); p.add_argument("name"); p.add_argument("--db", type=float, default=15); p.add_argument("--secs", type=float, default=1.5); p.add_argument("--use-mute", action="store_true")
    p = sub.add_parser("kodi-pause"); p.add_argument("on_off", choices=["on", "off"])
    p = sub.add_parser("restore"); p.add_argument("name")
    a = ap.parse_args(argv)

    if a.dry_run:
        log("dry-run", step=a.step, args={k: str(v) for k, v in vars(a).items() if k != "dry_run"})
        return 0

    if a.step == "state":
        st = {"receiver": receiver_read(a.receiver)}
        try:
            st["kodi"] = kodi_playing()
        except Exception as err:   # Kodi off or unreachable: record it, change nothing
            st["kodi"] = f"unreachable: {type(err).__name__}"
        log("state", name=a.save, **st)
        if a.save:
            LOG_DIR.mkdir(parents=True, exist_ok=True)
            (LOG_DIR / f"snapshot-{a.save}.json").write_text(json.dumps(st, ensure_ascii=False))
    elif a.step == "vol-scale":
        st = receiver_read(a.receiver)
        raw = mvl_raw(st)
        log("vol-scale", mvl_hex=st["MVL"], raw=raw, if_half_db_steps=raw / 2,
            ask="does the receiver's display show the half-dB value (or the raw one)?")
    elif a.step == "ramp-down":
        ceiling = mvl_raw(saved(a.name)["receiver"])
        now = mvl_raw(receiver_read(a.receiver))
        target = max(0, min(now, ceiling) - db_to_raw(a.db, a.raw_per_db))
        log("ramp-down", db=a.db, **ramp(a.receiver, min(now, ceiling), target, a.secs, ceiling))
    elif a.step == "ramp-up":
        ceiling = mvl_raw(saved(a.name)["receiver"])
        now = mvl_raw(receiver_read(a.receiver))
        log("ramp-up", **ramp(a.receiver, now, ceiling, a.secs, ceiling))
    elif a.step == "mute":
        log("mute", on=a.on_off, replies=eiscp(a.receiver, ["AMT01" if a.on_off == "on" else "AMT00"], wait=0.3))
    elif a.step == "put-line":
        log("put-line", secs=put_line(a, a.wav))
    elif a.step == "line":
        log("line", **play_line(a))
    elif a.step == "kodi-pause":
        log("kodi-pause", on=a.on_off, replies=kodi_set_paused(a.on_off == "on"))
    elif a.step == "duck-line":
        snap = saved(a.name)
        r = receiver_read(a.receiver)
        kodi_on_screen = r.get("SLI") == "05" and any(p["speed"] == 1 for p in kodi_playing())
        if kodi_on_screen:
            # Design 1: Kodi is what plays, so pause it rather than duck the receiver.
            kodi_set_paused(True)
            line = play_line(a)
            kodi_set_paused(False)
            log("duck-line", path="kodi-pause", line=line)
        else:
            ceiling, now = mvl_raw(snap["receiver"]), mvl_raw(r)
            if a.use_mute:
                eiscp(a.receiver, ["AMT01"], wait=0.3)
                line = play_line(a)
                eiscp(a.receiver, ["AMT00"], wait=0.3)
                log("duck-line", path="mute-level", line=line)
            else:
                start = min(now, ceiling)
                down = ramp(a.receiver, start, max(0, start - db_to_raw(a.db, a.raw_per_db)), a.secs, ceiling)
                line = play_line(a)
                up = ramp(a.receiver, mvl_raw(receiver_read(a.receiver)), start, a.secs, ceiling)
                log("duck-line", path="ramp", down=down, line=line, up=up)
    elif a.step == "restore":
        snap = saved(a.name)["receiver"]
        # Only two-hex-digit values are written back; "N/A" (an answer while
        # the zone is off) restores nothing.
        cmds = [f"{k}{snap[k]}" for k in ("MVL", "AMT")
                if len(snap.get(k, "")) == 2 and all(c in "0123456789ABCDEF" for c in snap[k])]
        replies = eiscp(a.receiver, cmds, wait=0.3)
        kodi_note = None
        try:
            was = saved(a.name).get("kodi")
            if isinstance(was, list) and any(p.get("speed") == 1 for p in was):
                kodi_note = kodi_set_paused(False)
        except Exception as err:
            kodi_note = f"kodi: {type(err).__name__}"
        subprocess.run(ssh_base(a) + [f"rm -rf {PI_DIR}"], check=False)
        log("restore", name=a.name, sent=cmds, replies=replies, kodi=kodi_note,
            now=receiver_read(a.receiver))
    return 0


if __name__ == "__main__":
    sys.exit(main())
