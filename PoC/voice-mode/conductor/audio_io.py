# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Microphone, speaker, and their file stand-ins.

Input is 16 kHz PCM16 mono in 20 ms frames (Silero VAD, Smart Turn and
Whisper all want 16 kHz). Output is the talker's 24 kHz PCM16 mono, played
through a buffer that can be dropped at once on barge-in. In file mode the
"speaker" is a clock that consumes the buffer in real time, so timing is the
same as with a device and nothing is ever played aloud.
"""

import asyncio
import threading
import time
import wave
from collections import deque

import numpy as np

IN_RATE = 16000
OUT_RATE = 24000
FRAME = IN_RATE // 50  # 20 ms
FRAME_BYTES = FRAME * 2


def load_wav_16k(path) -> np.ndarray:
    import soxr

    with wave.open(str(path), "rb") as w:
        if w.getsampwidth() != 2:
            raise SystemExit(f"{path}: need 16-bit PCM WAV")
        rate, channels = w.getframerate(), w.getnchannels()
        pcm = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)
    if channels > 1:
        pcm = pcm.reshape(-1, channels).mean(axis=1).astype(np.int16)
    if rate != IN_RATE:
        pcm = soxr.resample(pcm, rate, IN_RATE).astype(np.int16)
    return pcm


def voiced_span(pcm: np.ndarray, rate=IN_RATE):
    """First and one-past-last sample of the 20 ms windows with speech energy."""
    win = rate // 50
    n = len(pcm) // win
    if n == 0:
        return 0, len(pcm)
    rms = np.sqrt((pcm[: n * win].astype(np.float32).reshape(n, win) ** 2).mean(axis=1))
    voiced = np.nonzero(rms > 300)[0]
    return (int(voiced[0] * win), int((voiced[-1] + 1) * win)) if len(voiced) else (0, len(pcm))


class Player:
    """The talker's audio on its way to the speaker.

    `enqueue` adds a response's audio, tagged with its response id; `flush`
    drops everything not yet played (barge-in) and says how much of the
    current response was heard. `on_start(tag)` fires when a response's first
    sample is played, `on_drained(tag)` when the buffer runs dry after it.
    Both are called on the event loop.

    A talker that streams slower than real time (MiniCPM-o on gpu-server-002
    sends whole 0.48 s chunks and can fall behind) makes the buffer run dry
    mid-reply: a stall. The audio before a stall ends with a FADE_SAMPLES
    fade and the audio after it starts with one, so a stall is a pause and
    never a click (a waveform cut at a non-zero sample). Once a reply has
    stalled it resumes only when `rebuffer_secs` of it are queued, or it is
    complete (`complete(tag)`), or a later reply is queued behind it; 0
    resumes with whatever arrives, as before. The first audio of a reply is
    never held.
    """

    FADE_SAMPLES = 120  # 5 ms at 24 kHz: below what is heard as a fade, enough to remove the click

    def __init__(self, loop, on_start=None, on_drained=None, recorder=None, rebuffer_secs=0.0):
        self.loop = loop
        self.rebuffer_bytes = int(rebuffer_secs * OUT_RATE) * 2
        self.completed = set()  # tags whose audio has all arrived
        self.on_start = on_start
        self.on_drained = on_drained
        self.recorder = recorder
        self.lock = threading.Lock()
        self.chunks = deque()  # [tag, bytearray]
        self.current = None  # tag being played
        self.played = {}  # tag -> bytes played
        self.queued_bytes = 0
        self.marks = {}  # tag -> [(byte offset, callback)]: callback(tag, t) once playback passes it
        # When the speaker last went silent (ran dry or was flushed). Written
        # under the lock together with `current`, so a reader of snapshot()
        # sees "not playing" and the moment it stopped as one fact; on_drained
        # reaches the event loop only later, and a scheduler that waited for
        # it could take "not playing" for "quiet for a long time".
        self.idle_since = time.time()

    @property
    def playing(self):
        return self.current is not None or self.queued_bytes > 0

    def snapshot(self):
        """(playing, idle_since), read atomically with respect to take() and flush()."""
        with self.lock:
            return self.playing, self.idle_since

    def enqueue(self, pcm: bytes, tag):
        if not pcm:
            return
        with self.lock:
            if self.chunks and self.chunks[-1][0] == tag:
                self.chunks[-1][1] += pcm
            else:
                self.chunks.append([tag, bytearray(pcm)])
            self.queued_bytes += len(pcm)

    def complete(self, tag):
        """All of `tag`'s audio has arrived: what is left plays whatever its length."""
        with self.lock:
            self.completed.add(tag)

    def _held(self, tag, data) -> bool:
        """Whether a stalled reply waits for more before it resumes (under the lock)."""
        if not self.rebuffer_bytes or not self.played.get(tag) or tag in self.completed:
            return False
        if len(self.chunks) > 1:  # a later reply is queued: this one gets nothing more
            return False
        return len(data) < self.rebuffer_bytes

    @classmethod
    def _fade(cls, buf, start, end, rising):
        """Ramp the PCM16 samples of buf[start:end] (bytes) linearly, in place."""
        n = (end - start) // 2
        if n <= 0:
            return
        pcm = np.frombuffer(bytes(buf[start:end]), dtype=np.int16).astype(np.float32)
        ramp = np.linspace(0.0, 1.0, n, endpoint=False, dtype=np.float32) + 1.0 / n
        if not rising:
            ramp = ramp[::-1] - 1.0 / n
        buf[start:end] = (pcm * ramp).astype(np.int16).tobytes()

    def flush(self):
        """Stop at once. Returns (tag, seconds of it that were played)."""
        with self.lock:
            tag = self.current
            self.chunks.clear()
            self.queued_bytes = 0
            self.current = None
            self.idle_since = time.time()
        return tag, self.played.get(tag, 0) / 2 / OUT_RATE

    def mark(self, tag, offset_bytes, callback):
        """Call callback(tag, t) on the event loop when playback of `tag` reaches offset_bytes."""
        with self.lock:
            if self.played.get(tag, 0) > offset_bytes:
                self.loop.call_soon_threadsafe(callback, tag, time.time())
            else:
                self.marks.setdefault(tag, []).append((offset_bytes, callback))

    def played_ms(self, tag):
        return self.played.get(tag, 0) / 2 / OUT_RATE * 1000

    def take(self, nbytes) -> bytes:
        """Called by the clock (file mode) or the device callback: the next nbytes."""
        out = bytearray()
        started, drained, reached = [], [], []
        with self.lock:
            while len(out) < nbytes and self.chunks:
                tag, data = self.chunks[0]
                if tag != self.current:
                    if self.current is None and self._held(tag, data):
                        break  # a stalled reply, rebuffering
                    if self.current is not None:
                        drained.append(self.current)
                    if self.played.get(tag):  # resuming after a stall: fade in
                        self._fade(data, 0, min(len(data), self.FADE_SAMPLES * 2) & ~1, rising=True)
                    self.current = tag
                    started.append(tag)
                piece = data[: nbytes - len(out)]
                del data[: len(piece)]
                at = len(out)
                out += piece
                before = self.played.get(tag, 0)
                self.played[tag] = before + len(piece)
                for mark in list(self.marks.get(tag, ())):
                    if mark[0] < before + len(piece):
                        self.marks[tag].remove(mark)
                        # its sample plays (mark - before) bytes into this block
                        reached.append((mark[1], tag, (at + mark[0] - before) / 2 / OUT_RATE))
                self.queued_bytes -= len(piece)
                if not data:
                    self.chunks.popleft()
            if not self.chunks and self.current is not None and len(out) < nbytes:
                # Ran dry (the end of the reply, or a stall): fade out what this block holds of it.
                self._fade(out, max(0, len(out) - self.FADE_SAMPLES * 2), len(out), rising=False)
                drained.append(self.current)
                self.current = None
                # The rest of this block is silence, so the speaker is quiet from now.
                self.idle_since = time.time()
        now = time.time()
        if out and self.recorder is not None:
            self.recorder.add("talker", now, bytes(out))
        for tag in started:
            self.loop.call_soon_threadsafe(self._fire, self.on_start, tag, now)
        for tag in drained:
            self.loop.call_soon_threadsafe(self._fire, self.on_drained, tag, now)
        for callback, tag, offset in reached:
            self.loop.call_soon_threadsafe(callback, tag, now + offset)
        return bytes(out) + b"\0" * (nbytes - len(out))

    @staticmethod
    def _fire(callback, tag, now):
        if callback:
            callback(tag, now)


class ClockOutput:
    """File mode's speaker: consumes the player's buffer in real time."""

    def __init__(self, player):
        self.player = player
        self.task = None

    def start(self):
        self.task = asyncio.create_task(self._run())

    async def _run(self):
        chunk = OUT_RATE // 50 * 2  # 20 ms
        t0 = time.monotonic()
        n = 0
        while True:
            if self.player.playing:
                self.player.take(chunk)
            n += 1
            delay = t0 + n * 0.02 - time.monotonic()
            await asyncio.sleep(max(0, delay))

    def stop(self):
        if self.task:
            self.task.cancel()


class DeviceOutput:
    def __init__(self, player, device=None):
        import sounddevice as sd

        self.player = player
        self.stream = sd.RawOutputStream(samplerate=OUT_RATE, channels=1, dtype="int16", device=device,
                                         blocksize=OUT_RATE // 50, callback=self._callback)

    def _callback(self, outdata, frames, _time, _status):
        outdata[:] = self.player.take(frames * 2)

    def start(self):
        self.stream.start()

    def stop(self):
        self.stream.stop()
        self.stream.close()


class DeviceInput:
    """The microphone: 20 ms frames of 16 kHz PCM16 into an asyncio queue."""

    def __init__(self, loop, queue, device=None):
        import sounddevice as sd

        self.loop = loop
        self.queue = queue
        self.stream = sd.RawInputStream(samplerate=IN_RATE, channels=1, dtype="int16", device=device,
                                        blocksize=FRAME, callback=self._callback)

    def _callback(self, indata, _frames, _time, _status):
        self.loop.call_soon_threadsafe(self.queue.put_nowait, bytes(indata))

    def start(self):
        self.stream.start()

    def stop(self):
        self.stream.stop()
        self.stream.close()


def list_devices():
    import sounddevice as sd

    print(sd.query_devices())


class Recorder:
    """Both sides of the conversation, rendered at the end as a stereo WAV
    (left: the user's input, right: what the talker actually played)."""

    def __init__(self):
        self.parts = {"user": [], "talker": []}
        self.t0 = None

    def add(self, side, t, pcm):
        if self.t0 is None:
            self.t0 = t
        self.parts[side].append((t, pcm))

    def write(self, path):
        import soxr

        if self.t0 is None:
            return 0.0
        tracks = {}
        for side, rate in (("user", IN_RATE), ("talker", OUT_RATE)):
            pieces = self.parts[side]
            if not pieces:
                tracks[side] = np.zeros(0, dtype=np.int16)
                continue
            # Place contiguous runs at their wall-clock offset.
            end = max(int((t - self.t0) * OUT_RATE) + len(p) // 2 * OUT_RATE // rate for t, p in pieces)
            track = np.zeros(end + OUT_RATE, dtype=np.int16)
            cursor = None
            for t, p in pieces:
                samples = np.frombuffer(p, dtype=np.int16)
                if rate != OUT_RATE:
                    samples = soxr.resample(samples, rate, OUT_RATE).astype(np.int16)
                at = int((t - self.t0) * OUT_RATE)
                # Frames arrive in bursts; keep them back to back when close.
                if cursor is not None and abs(at - cursor) < OUT_RATE // 10:
                    at = cursor
                track[at: at + len(samples)] = samples[: max(0, len(track) - at)]
                cursor = at + len(samples)
            tracks[side] = track
        n = max(len(t) for t in tracks.values())
        stereo = np.zeros((n, 2), dtype=np.int16)
        stereo[: len(tracks["user"]), 0] = tracks["user"]
        stereo[: len(tracks["talker"]), 1] = tracks["talker"]
        with wave.open(str(path), "wb") as w:
            w.setnchannels(2)
            w.setsampwidth(2)
            w.setframerate(OUT_RATE)
            w.writeframes(stereo.tobytes())
        return n / OUT_RATE
