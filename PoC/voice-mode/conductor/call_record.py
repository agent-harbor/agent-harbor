# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The staged call's record (VUC-D1.5).

The operator chose to keep the audio of his turns (answers of 2026-11-25,
Q6 (b)), with the text transcript, the timings and the decisions, on the host
that runs the call, as evidence for VUC-T7 and VUC-C9, never uploaded, and
his to delete. One directory per call:

    <root>/<call-id>/            0700
      call.json                  0600  kind, talker, brief, times, end reason,
                                       transcript, findings, timings, decisions,
                                       and the trace: every stage the conductor marked
                                       (VAD, Smart Turn, STT, talker, brain, ...)
      turns/turn-NNN.wav         0600  each user turn as STT received it (16 kHz mono PCM16)
      verdict.md                 0600  the thinking assistant's final verdict of the call (the
                                       operator's addendum of 2026-11-26), written by the call
                                       server from the brain's answer; the brain writes nothing

Files are created with their final mode (os.open with 0o600), never widened
afterwards, so no other user can read the operator's speech even briefly.
"""

from __future__ import annotations

import json
import os
import time
import wave
from pathlib import Path

LABEL = "evidence for VUC-T7 and VUC-C9 (the operator's own speech; not uploaded)"
RATE = 16000


def _mkdir_private(path: Path):
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(path, 0o700)  # mkdir's mode is masked by the umask; the record must be 0700 whatever it is


def _open_private(path: Path):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    os.fchmod(fd, 0o600)
    return os.fdopen(fd, "wb")


class CallRecord:
    def __init__(self, root, call_id, *, kind, talker, brief_title):
        if not call_id or "/" in call_id or call_id.startswith("."):
            raise ValueError(f"not a call id: {call_id!r}")
        self.root = Path(root).expanduser()
        _mkdir_private(self.root)
        self.dir = self.root / call_id
        _mkdir_private(self.dir)
        self.data = {"call_id": call_id, "label": LABEL, "kind": kind, "talker": talker,
                     "brief_title": brief_title, "started": time.time(), "transcript": [], "findings": [],
                     "timings": [], "decisions": [], "turn_audio": [], "ended": None,
                     # One clock for the whole trace: the conductor's (time.time(), which every
                     # stage is marked with), as seconds since this record opened ("rel").
                     "clock": {"wall0": time.time(), "unit": "s"}, "trace": []}
        # An inbox call's current item (1-based; call_server.py sets it): every
        # trace entry, page event and turn recording is tagged with it, so the
        # report can tell the items apart. None for a single-item call.
        self.item = None
        # The user's turns kept as WAVs (the operator's Q6 (b)); a product call may say
        # not to (the engine's prepare: record.keep_audio).
        self.keep_audio = True

    def rel(self, t: float) -> float:
        """`t` (time.time()) on the call's clock: seconds since the record opened."""
        return round(max(0.0, t - self.data["clock"]["wall0"]), 4)

    def write_private(self, name: str, text: str) -> Path:
        """A text file of the record (0600), by name inside the record's directory."""
        if not name or "/" in name or name.startswith("."):
            raise ValueError(f"not a record file name: {name!r}")
        path = self.dir / name
        with _open_private(path) as f:
            f.write(text.encode())
        return path

    def trace(self, event: dict):
        """One stage the conductor marked ({"stage", "t", ...}), kept with its offset on the call's clock."""
        entry = dict(event)
        if self.item is not None:
            entry.setdefault("item", self.item)
        t = entry.get("t")
        if isinstance(t, (int, float)):
            entry["rel"] = round(max(0.0, t - self.data["clock"]["wall0"]), 4)
        self.data["trace"].append(entry)

    def add_turn_audio(self, turn: int, pcm16k: bytes) -> str | None:
        """Write one user turn as a WAV; its path relative to the record, or None
        when the record keeps no audio."""
        if not self.keep_audio:
            return None
        _mkdir_private(self.dir / "turns")
        # A reset item's turns count from 1 again: the item keeps their files apart.
        rel = f"turns/turn-{turn:03d}.wav" if self.item is None else f"turns/item-{self.item}-turn-{turn:03d}.wav"
        with _open_private(self.dir / rel) as f, wave.open(f, "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(RATE)
            w.writeframes(pcm16k)
        if rel not in self.data["turn_audio"]:
            self.data["turn_audio"].append(rel)
        return rel

    def event(self, event: dict):
        """A page event: kept under the part of the record it belongs to."""
        stamped = dict(event, t=round(time.time(), 3))
        if self.item is not None:
            stamped.setdefault("item", self.item)
        kind = event.get("type")
        if kind == "transcript":
            self.data["transcript"].append(stamped)
        elif kind == "finding":
            self.data["findings"].append(stamped)
        elif kind == "timing":
            self.data["timings"].append(stamped)
        elif kind == "decision":
            self.data["decisions"].append(stamped)
        elif kind == "open":  # a promised check that found nothing (call_mode.FOLLOW_UP)
            self.data.setdefault("open", []).append(stamped)
        elif kind == "ended":
            self.data["ended"] = event.get("reason")
            self.data["ended_at"] = stamped["t"]

    def write_verdict(self, text: str, item: int | None = None) -> Path:
        """verdict.md (0600): the thinking assistant's final verdict of the call, as it answered it;
        verdict-<item>.md for one item of an inbox call."""
        return self.write_private("verdict.md" if item is None else f"verdict-{item}.md", text)

    def write_verdict_revision(self, text: str | None, item: int | None = None):
        """verdict-<item>.revision.md (0600): a reopened item's new verdict while the confirmed
        one stands (call_server.py); None removes it, once it is confirmed or discarded."""
        name = "verdict.revision.md" if item is None else f"verdict-{item}.revision.md"
        if text is None:
            (self.dir / name).unlink(missing_ok=True)
            return None
        return self.write_private(name, text)

    def page_stats(self, message: dict):
        """The page's playback and connection (call_server.py's player_stats): the
        latest counters, and every buffer sample, stamped on the call's clock."""
        audio = self.data.setdefault("audio", {})
        now_rel = time.time() - self.data["clock"]["wall0"]
        player = message.get("player")
        if isinstance(player, dict):
            samples = audio.get("player", {}).get("samples", [])
            for sample in message.get("samples") or []:
                if isinstance(sample, dict):
                    try:
                        age = float(sample.get("age_ms") or 0) / 1000
                    except (TypeError, ValueError):
                        continue
                    samples.append({"rel": round(max(0.0, now_rel - age), 3),
                                    "buffered_secs": sample.get("buffered_secs")})
            audio["player"] = {**{k: v for k, v in player.items() if k != "samples"}, "samples": samples}
        if isinstance(message.get("ws"), dict):
            audio["ws"] = message["ws"]

    def close(self, conductor=None):
        """Write call.json (again, if called twice: the last state wins)."""
        if conductor is not None:
            self.data["refused_frames"] = getattr(conductor, "refused_frames", None)
            stats = getattr(conductor, "audio_stats", None)
            if stats is not None:
                # Beside what the page reported (player, ws: call_server.py), never over it.
                self.data.setdefault("audio", {}).update(stats())
        with _open_private(self.dir / "call.json") as f:
            f.write(json.dumps(self.data, indent=1, default=str).encode())
        return self.dir
