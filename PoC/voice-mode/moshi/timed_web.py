# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""moshi_mlx.local_web with a live timing readout.

Moshi is full duplex: there are no turns, every 80 ms frame goes through
Mimi encode (CPU) -> one model step (GPU) -> Mimi decode (CPU), and the
server must keep up with real time. This launcher wraps those three stages
and prints, as it happens:

- a health line every 2 s: per-frame encode / model step / decode times
  against the 80 ms budget, and how far the output lags behind the input;
- speech events from a simple energy detector on both sides: when you start
  and stop talking, when Moshi starts and stops, and the gap between them
  (or that it talked over you);
- Moshi's inner text track, as the model produces it.

It runs the stock server otherwise (`main()` and its arguments are
unchanged). On macOS multiprocessing spawns, so both the web process and the
model process import this module and get the wrappers.
"""

import collections
import statistics
import sys
import threading
import time

import numpy as np

import moshi_mlx.local_web as web
from moshi_mlx import models

FRAME_SECONDS = 0.08
SPEECH_DBFS = -42.0  # frame energy above which a side counts as speaking
HANGOVER_FRAMES = 6  # ~0.5 s of quiet ends a stretch of speech


def clock(t):
    return time.strftime("%H:%M:%S", time.localtime(t)) + f".{int(t * 100) % 100:02d}"


def say(msg):
    print(f"  {clock(time.time())}  {msg}", flush=True)


def dbfs(pcm):
    rms = float(np.sqrt(np.mean(np.square(pcm.astype(np.float32))))) if pcm.size else 0.0
    return 20 * np.log10(max(rms, 1e-9))


class SpeechTracker:
    """Energy-based start/stop of speech for one side of the conversation."""

    def __init__(self, label, on_change):
        self.label = label
        self.on_change = on_change
        self.speaking = False
        self.quiet = 0

    def frame(self, pcm, at):
        loud = dbfs(pcm) > SPEECH_DBFS
        if loud:
            self.quiet = 0
            if not self.speaking:
                self.speaking = True
                self.on_change(self.label, True, at)
        elif self.speaking:
            self.quiet += 1
            if self.quiet >= HANGOVER_FRAMES:
                self.speaking = False
                # The stretch ended when the quiet began.
                self.on_change(self.label, False, at - (HANGOVER_FRAMES - 1) * FRAME_SECONDS)


# --- web process: Mimi encode/decode and both audio streams ---------------

_stats = {"encode": collections.deque(maxlen=50), "decode": collections.deque(maxlen=50)}
_counts = {"in": 0, "out": 0, "first_in": None}
_state = {"you_stopped": None, "you_speaking": False}


def _speech_change(label, started, at):
    if label == "you":
        _state["you_speaking"] = started
        if started:
            say("you started speaking")
        else:
            _state["you_stopped"] = at
            say("you stopped speaking")
    else:
        if started:
            if _state["you_speaking"]:
                say("Moshi started speaking while you were talking (overlap)")
            elif _state["you_stopped"] is not None:
                say(f"Moshi started speaking, {at - _state['you_stopped']:.2f}s after you stopped")
            else:
                say("Moshi started speaking")
        else:
            say("Moshi stopped speaking")


_you = SpeechTracker("you", _speech_change)
_moshi = SpeechTracker("moshi", _speech_change)


class TimedStreamTokenizer:
    """rustymimi.StreamTokenizer with per-frame latency and energy tracking."""

    def __init__(self, *args, **kwargs):
        self._inner = _RealTokenizer(*args, **kwargs)
        self._enc_sent = collections.deque()
        self._dec_sent = collections.deque()
        self._live = False

    def encode(self, pcm):
        now = time.time()
        self._enc_sent.append(now)
        if self._live:
            _counts["in"] += 1
            _counts["first_in"] = _counts["first_in"] or now
            _you.frame(pcm, now)
        return self._inner.encode(pcm)

    def get_encoded(self):
        data = self._inner.get_encoded()
        if data is not None and self._enc_sent:
            _stats["encode"].append(time.time() - self._enc_sent.popleft())
        return data

    def decode(self, tokens):
        self._dec_sent.append(time.time())
        return self._inner.decode(tokens)

    def get_decoded(self):
        data = self._inner.get_decoded()
        if data is not None:
            now = time.time()
            if self._dec_sent:
                _stats["decode"].append(now - self._dec_sent.popleft())
            if self._live:
                _counts["out"] += 1
                _moshi.frame(data, now)
        return data


_RealTokenizer = web.rustymimi.StreamTokenizer


def _health_loop():
    while True:
        time.sleep(2)
        if _counts["first_in"] is None:
            continue
        enc, dec = list(_stats["encode"]), list(_stats["decode"])
        if not enc or not dec:
            continue
        lag = (_counts["in"] - _counts["out"]) * FRAME_SECONDS
        flag = "  <-- over the 80 ms budget" if max(statistics.median(enc), statistics.median(dec)) > 0.08 else ""
        print(f"  {clock(time.time())}  [web] Mimi encode {statistics.median(enc) * 1000:4.0f} ms "
              f"(max {max(enc) * 1000:4.0f}), decode {statistics.median(dec) * 1000:4.0f} ms "
              f"(max {max(dec) * 1000:4.0f}) per 80 ms frame; output behind input by {lag:5.2f}s{flag}",
              flush=True)


_real_web_server = web.web_server


def timed_web_server(*args, **kwargs):
    web.rustymimi.StreamTokenizer = TimedStreamTokenizer
    real_warmup = web.full_warmup

    def warmup_then_go_live(audio_tokenizer, *a, **k):
        real_warmup(audio_tokenizer, *a, **k)
        audio_tokenizer._live = True  # count only the conversation, not warm-up frames
        threading.Thread(target=_health_loop, daemon=True).start()
        say("timing on: talk, and watch the events below")

    web.full_warmup = warmup_then_go_live
    return _real_web_server(*args, **kwargs)


# --- model process: one LM step per frame, and Moshi's inner text ----------

_steps = collections.deque(maxlen=50)
_text = {"line": "", "since": None}
_real_step = models.LmGen.step


def timed_step(self, *args, **kwargs):
    started = time.time()
    out = _real_step(self, *args, **kwargs)
    _steps.append(time.time() - started)
    return out


def _model_health_loop():
    while True:
        time.sleep(2)
        if _steps:
            steps = list(_steps)
            flag = "  <-- over the 80 ms budget" if statistics.median(steps) > 0.08 else ""
            print(f"  {clock(time.time())}  [gpu] model step {statistics.median(steps) * 1000:4.0f} ms "
                  f"(max {max(steps) * 1000:4.0f}) per 80 ms frame{flag}", flush=True)
        if _text["line"].strip() and time.time() - (_text["since"] or 0) > 1.0:
            print(f"  {clock(_text['since'])}  Moshi (text): {_text['line'].strip()}", flush=True)
            _text["line"], _text["since"] = "", None


_real_model_server = web.model_server


def timed_model_server(client_to_server, server_to_client, *args, **kwargs):
    models.LmGen.step = timed_step

    class TextTap:
        """server_to_client, but text pieces are also printed here."""

        def __getattr__(self, name):
            return getattr(server_to_client, name)

        def put_nowait(self, item):
            kind, data = item if isinstance(item, tuple) else (None, None)
            if kind == 1:
                if _text["since"] is None:
                    _text["since"] = time.time()
                _text["line"] += data
            return server_to_client.put_nowait(item)

    threading.Thread(target=_model_health_loop, daemon=True).start()
    return _real_model_server(client_to_server, TextTap(), *args, **kwargs)


web.web_server = timed_web_server
web.model_server = timed_model_server

if __name__ == "__main__":
    sys.argv[0] = "moshi_mlx.local_web"
    web.main()
