# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Minimal local web client for browser mode: serves one page and mints dev-server tokens.

    python web.py [--port 8790]   # then open http://localhost:8790

The page joins a fresh room on the local `livekit-server --dev` (ws://localhost:7880) with the
microphone on (browser echo cancellation, noise suppression, AGC); the agent from
`agent.py dev` is dispatched into the room automatically.
"""

from __future__ import annotations

import argparse
import os
import uuid

from aiohttp import web
from livekit import api

LIVEKIT_URL = os.environ.get("LIVEKIT_URL", "ws://localhost:7880")
API_KEY = os.environ.get("LIVEKIT_API_KEY", "devkey")
API_SECRET = os.environ.get("LIVEKIT_API_SECRET", "secret")

PAGE = r"""<!doctype html>
<meta charset="utf-8">
<title>Voice PoC: LiveKit Agents</title>
<style>
  body { font: 15px/1.45 system-ui, sans-serif; max-width: 46rem; margin: 2rem auto; padding: 0 1rem; }
  button { font-size: 1rem; padding: .5rem 1.2rem; }
  #state { margin-left: 1rem; font-weight: 600; }
  #log { margin-top: 1.5rem; }
  .user { color: #555; } .agent { color: #0a5; }
  .line { margin: .3rem 0; }
</style>
<h2>Agent Harbor voice PoC: LiveKit Agents</h2>
<p>Local LiveKit dev server, local STT/TTS, brain at the configured BRAIN_URL.
Talk normally; interrupt the agent whenever you like.</p>
<button id="btn">Connect</button><span id="state">disconnected</span>
<div id="log"></div>
<script src="https://cdn.jsdelivr.net/npm/livekit-client@2/dist/livekit-client.umd.min.js"></script>
<script>
const { Room, RoomEvent, Track } = LivekitClient;
let room = null;
const btn = document.getElementById('btn'), stateEl = document.getElementById('state'),
      log = document.getElementById('log');
const lines = new Map();

function line(id, who, text) {
  let el = lines.get(id);
  if (!el) {
    el = document.createElement('div'); el.className = 'line ' + who;
    log.prepend(el); lines.set(id, el);
  }
  el.textContent = (who === 'user' ? 'you: ' : 'agent: ') + text;
}

async function connect() {
  const { url, token } = await (await fetch('/token')).json();
  room = new Room({ adaptiveStream: true, dynacast: true });
  room.on(RoomEvent.TrackSubscribed, (track) => {
    if (track.kind === Track.Kind.Audio) document.body.appendChild(track.attach());
  });
  room.on(RoomEvent.ParticipantAttributesChanged, (attrs, p) => {
    if (attrs['lk.agent.state']) stateEl.textContent = 'agent: ' + attrs['lk.agent.state'];
  });
  room.on(RoomEvent.Disconnected, () => { stateEl.textContent = 'disconnected'; btn.textContent = 'Connect'; });
  room.registerTextStreamHandler('lk.transcription', async (reader, info) => {
    const who = info.identity === room.localParticipant.identity ? 'user' : 'agent';
    let text = '';
    for await (const chunk of reader) { text += chunk; line(reader.info.id, who, text); }
  });
  await room.connect(url, token);
  await room.localParticipant.setMicrophoneEnabled(true, {
    echoCancellation: true, noiseSuppression: true, autoGainControl: true,
  });
  stateEl.textContent = 'connected, waiting for agent';
  btn.textContent = 'Disconnect';
}

btn.onclick = async () => {
  btn.disabled = true;
  try {
    if (room && room.state !== 'disconnected') { await room.disconnect(); room = null; }
    else await connect();
  } catch (e) { stateEl.textContent = 'error: ' + e.message; console.error(e); }
  btn.disabled = false;
};
</script>
"""


async def index(_: web.Request) -> web.Response:
    return web.Response(text=PAGE, content_type="text/html")


async def token(_: web.Request) -> web.Response:
    room = f"voice-poc-{uuid.uuid4().hex[:8]}"
    jwt = (
        api.AccessToken(API_KEY, API_SECRET)
        .with_identity(f"user-{uuid.uuid4().hex[:6]}")
        .with_name("You")
        .with_grants(api.VideoGrants(room_join=True, room=room))
        .to_jwt()
    )
    return web.json_response({"url": LIVEKIT_URL, "token": jwt, "room": room})


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--port", type=int, default=8790)
    a = p.parse_args()
    app = web.Application()
    app.router.add_get("/", index)
    app.router.add_get("/token", token)
    print(f"[web] open http://localhost:{a.port}", flush=True)
    web.run_app(app, host="127.0.0.1", port=a.port, print=None)


if __name__ == "__main__":
    main()
