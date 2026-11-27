#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""D23: the watched living-room session. One step per subcommand, each logged.

The operator approved this session on 2026-11-27 (voice-apps question 4, D23;
answers relayed by voice-mgr). It runs only while he watches and says "now",
step by step, from the runbook ~/.local/state/voice-mgr/voice-apps-d23-runbook.md.
It settles what question 4 § 4.2 left unknown: whether a TV toast shows over the
cable box, Netflix and YouTube; whether the receiver switches to the Pi and
back; whether Kodi's CECActivateSource makes the receiver and the TV follow;
and whether the TV's switchInput works as the fallback.

Rules this tool keeps:
- No setting is changed and nothing is installed on any device. The commands
  it sends select inputs, show toasts, and send one CEC request; `restore`
  returns every input (and the power states) to the snapshot taken first.
- The TV's pairing key (client-key) is a secret. `pair` writes it to the
  dev-credentials set `agent-harbor-voice` (metacraft-dev-guidelines
  policies/dev-credentials.md: $AGENT_HARBOR_VOICE_CREDENTIALS_DIR, else
  ~/.config/metacraft/dev-credentials/agent-harbor-voice/), file
  `lg-tv-ssap-client-key`, mode 0600. It is never printed or logged, and is
  sealed into infra afterwards.
- Device addresses are flags, not defaults: the repository names no home device.

Protocols:
- Onkyo eISCP over TCP 60128: a 16-byte "ISCP" header, then "!1" + command + CR
  (https://github.com/owagner/onkyo-eiscp).
- LG webOS SSAP over wss://<tv>:3001, through aiowebostv (Home Assistant's
  maintained client, Apache-2.0; https://github.com/home-assistant-libs/aiowebostv).
- Kodi JSON-RPC over TCP 9090 for read-only state, and Kodi's EventServer over
  UDP 9777 for the one built-in action CECActivateSource, which JSON-RPC cannot
  call (packet layout: Kodi tools/EventClients/lib/python/xbmcclient.py).

No mocks: this tool only ever talks to the real devices, and only in the
watched session; `--dry-run` prints what each step would send instead.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import socket
import struct
import sys
import time
from pathlib import Path

LOG_DIR = Path.home() / ".cache" / "agent-harbor" / "voice-poc" / "voice-apps" / "d23"
KEY_FILE = "lg-tv-ssap-client-key"


# --- the log -------------------------------------------------------------------

def log(event: str, **fields) -> None:
    """Append one JSON line to today's session log; never called with a secret."""
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    rec = {"t": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "event": event, **fields}
    with open(LOG_DIR / f"{time.strftime('%Y-%m-%d')}.jsonl", "a") as f:
        f.write(json.dumps(rec, ensure_ascii=False) + "\n")
    print(json.dumps(rec, ensure_ascii=False))


# --- the credential --------------------------------------------------------------

def key_path() -> Path:
    base = os.environ.get("AGENT_HARBOR_VOICE_CREDENTIALS_DIR") or str(
        Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
        / "metacraft" / "dev-credentials" / "agent-harbor-voice")
    return Path(base) / KEY_FILE


def read_key() -> str | None:
    p = key_path()
    try:
        return p.read_text().strip() or None
    except FileNotFoundError:
        return None


def write_key(key: str) -> None:
    p = key_path()
    p.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(p, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(key)
    os.chmod(p, 0o600)


# --- Onkyo eISCP -----------------------------------------------------------------

def _iscp_packet(cmd: str) -> bytes:
    data = f"!1{cmd}\r".encode()
    return b"ISCP" + struct.pack(">IIb3x", 16, len(data), 1) + data


def eiscp(host: str, cmds: list[str], wait: float = 0.8) -> list[str]:
    """Send ISCP commands and return every message the receiver sent back."""
    with socket.create_connection((host, 60128), timeout=4) as s:
        for c in cmds:
            s.sendall(_iscp_packet(c))
            time.sleep(wait)
        s.settimeout(1.5)
        buf = b""
        try:
            while chunk := s.recv(65536):
                buf += chunk
        except socket.timeout:
            pass
    out, i = [], 0
    while (j := buf.find(b"ISCP", i)) != -1 and j + 16 <= len(buf):
        hs, ds = struct.unpack(">II", buf[j + 4:j + 12])
        out.append(buf[j + hs:j + hs + ds].decode(errors="replace").strip().lstrip("!1"))
        i = j + hs + ds
    return out


def receiver_state(host: str) -> dict:
    msgs = eiscp(host, ["PWRQSTN", "SLIQSTN"])
    st = {}
    for m in msgs:
        if m.startswith("PWR"):
            st["power"] = m[3:5]
        elif m.startswith("SLI"):
            st["input"] = m[3:5]
    return st


# --- Kodi --------------------------------------------------------------------------

def kodi_rpc(host: str, method: str, params: dict | None = None) -> dict:
    with socket.create_connection((host, 9090), timeout=4) as s:
        s.settimeout(4)
        s.sendall(json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}).encode())
        buf = b""
        while True:
            buf += s.recv(65536)
            try:
                return json.loads(buf)
            except json.JSONDecodeError:
                continue


def kodi_state(host: str) -> dict:
    players = kodi_rpc(host, "Player.GetActivePlayers").get("result", [])
    win = kodi_rpc(host, "GUI.GetProperties", {"properties": ["currentwindow"]}).get("result", {})
    return {"players": players, "window": (win.get("currentwindow") or {}).get("label")}


def kodi_eventserver_builtin(host: str, builtin: str) -> None:
    """HELO, ACTION(EXECBUILTIN builtin), BYE over Kodi's EventServer (UDP 9777)."""
    uid = int(time.time()) & 0xFFFFFFFF

    def packet(ptype: int, payload: bytes) -> bytes:
        header = b"XBMC" + bytes([2, 0]) + struct.pack("!HIIHI", ptype, 1, 1, len(payload), uid) + b"\0" * 10
        return header + payload

    helo = b"agent-harbor-d23\0" + bytes([0]) + struct.pack("!HII", 0, 0, 0)
    action = bytes([0x01]) + builtin.encode() + b"\0"   # ACTION_EXECBUILTIN
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        for ptype, payload in ((0x01, helo), (0x0A, action), (0x02, b"")):
            s.sendto(packet(ptype, payload), (host, 9777))
            time.sleep(0.3)


# --- LG webOS SSAP -------------------------------------------------------------------

async def _tv(host: str, need_key: bool = True):
    from aiowebostv import WebOsClient  # imported here: the receiver and Kodi steps need no TV library
    key = read_key()
    if need_key and not key:
        raise SystemExit("no TV pairing key yet: run `pair` first")
    client = WebOsClient(host, key)
    await client.connect()
    return client


async def tv_state(host: str) -> dict:
    c = await _tv(host)
    try:
        power = await c.get_power_state()
        app = await c.get_current_app()
        inputs = await c.get_inputs()
        # The model and webOS version, read-only (D22 step 6 and call-surfaces Q2-D2 need them).
        # Only named fields are kept: system info also carries the serial number and software
        # info the MAC address (device_id), which identify the household's set and stay out of
        # the log.
        # The software call (com.webos.service.update) is refused with "401 insufficient
        # permissions" for this client's grant on webOS 22 (observed 2026-11-28), so a refusal
        # is recorded, not raised: the version is then read by the operator from the TV's menu.
        sysinfo = await c.get_system_info() or {}
        tv_info = {"modelName": sysinfo.get("modelName"), "receiverType": sysinfo.get("receiverType")}
        try:
            swinfo = await c.get_software_info() or {}
            tv_info.update({k: swinfo.get(k) for k in ("product_name", "model_name", "sw_type",
                                                       "major_ver", "minor_ver", "country")})
        except Exception as err:
            tv_info["software"] = f"refused: {type(err).__name__}"
        return {"power": power, "app": app, "info": tv_info,
                "inputs": [{"id": i.get("id"), "label": i.get("label"), "appId": i.get("appId"),
                            "connected": i.get("connected")} for i in (inputs or [])]}
    finally:
        await c.disconnect()


async def tv_pair(host: str) -> None:
    from aiowebostv import WebOsClient
    if read_key():
        log("pair-skipped", reason="a key is already stored")
        return
    c = WebOsClient(host, None)
    log("pair-prompt", note="press OK on the TV within 2 minutes")
    await c.connect()
    try:
        if not c.client_key:
            raise SystemExit("the TV did not return a key")
        write_key(c.client_key)
        log("pair-done", stored_at=str(key_path()), key_chars=len(c.client_key))
    finally:
        await c.disconnect()


async def tv_call(host: str, what: str, arg: str) -> None:
    c = await _tv(host)
    try:
        if what == "toast":
            await c.send_message(arg)
        elif what == "input":
            await c.set_input(arg)
        elif what == "app":
            await c.launch_app(arg)
    finally:
        await c.disconnect()


# --- the steps -----------------------------------------------------------------------

def snapshot(a) -> dict:
    snap = {"receiver": receiver_state(a.receiver), "kodi": kodi_state(a.kodi)}
    if read_key():
        try:
            snap["tv"] = asyncio.run(tv_state(a.tv))
        except Exception as err:  # the TV is off or not answering: record it, change nothing
            snap["tv"] = {"reachable": False, "error": type(err).__name__}
    return snap


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--tv", required=True)
    ap.add_argument("--receiver", required=True)
    ap.add_argument("--kodi", required=True)
    ap.add_argument("--dry-run", action="store_true")
    sub = ap.add_subparsers(dest="step", required=True)
    p = sub.add_parser("state"); p.add_argument("--save")
    sub.add_parser("pair")
    p = sub.add_parser("toast"); p.add_argument("text")
    p = sub.add_parser("receiver-input"); p.add_argument("code", help="two hex digits, e.g. 10")
    sub.add_parser("cec-activate")
    p = sub.add_parser("tv-input"); p.add_argument("input_id", help="e.g. HDMI_2")
    p = sub.add_parser("restore"); p.add_argument("name")
    a = ap.parse_args(argv)

    if a.dry_run:
        log("dry-run", step=a.step, args={k: v for k, v in vars(a).items() if k not in ("dry_run",)})
        return 0

    if a.step == "state":
        snap = snapshot(a)
        log("state", name=a.save, **snap)
        if a.save:
            (LOG_DIR / f"snapshot-{a.save}.json").write_text(json.dumps(snap, ensure_ascii=False))
    elif a.step == "pair":
        asyncio.run(tv_pair(a.tv))
    elif a.step == "toast":
        if len(a.text) > 60:
            raise SystemExit("a toast is at most 60 characters")
        asyncio.run(tv_call(a.tv, "toast", a.text))
        log("toast", text=a.text)
    elif a.step == "receiver-input":
        if len(a.code) != 2:
            raise SystemExit("the input code is two hex digits")
        log("receiver-input", code=a.code, replies=eiscp(a.receiver, [f"SLI{a.code.upper()}"]))
    elif a.step == "cec-activate":
        kodi_eventserver_builtin(a.kodi, "CECActivateSource")
        time.sleep(3)
        log("cec-activate", receiver=receiver_state(a.receiver))
    elif a.step == "tv-input":
        asyncio.run(tv_call(a.tv, "input", a.input_id))
        log("tv-input", input_id=a.input_id)
    elif a.step == "restore":
        snap = json.loads((LOG_DIR / f"snapshot-{a.name}.json").read_text())
        r = snap.get("receiver", {})
        if r.get("input"):
            eiscp(a.receiver, [f"SLI{r['input']}"])
        tv = snap.get("tv")
        if tv and tv.get("reachable") is False:
            log("restore-note", note="the TV was off at the start: turn it off with the remote")
        elif tv and tv.get("app"):
            app = tv["app"]
            by_app = {i["appId"]: i["id"] for i in tv.get("inputs", []) if i.get("appId")}
            if app in by_app:
                asyncio.run(tv_call(a.tv, "input", by_app[app]))
            else:
                asyncio.run(tv_call(a.tv, "app", app))
        if r.get("power") == "00":
            eiscp(a.receiver, ["PWR00"])
        log("restore", name=a.name, now=snapshot(a))
    return 0


if __name__ == "__main__":
    sys.exit(main())
