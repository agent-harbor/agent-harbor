# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Guided recording session for the wake-name and speaker-verification measurements.

Shows one prompt at a time; press Enter, read it aloud, and recording stops by
itself after a short silence (or press Enter again to stop). Each take can be
kept, re-taken, listened to, or skipped. Files are 16 kHz mono 16-bit WAVs;
every kept take is listed in manifest.jsonl next to them:

    {"file": "user-positive-03.wav", "speaker": "user", "kind": "positive",
     "name": "harbor", "style": "pause", "text": "Harbor... what's the status of the build?",
     "id": "positive-03"}

kind is one of: positive (the name opens the utterance), near_miss (sounds like
the name, or the name not at the start), neutral, enroll (long passages for the
voice profile), reference (openWakeWord's "hey jarvis").

--fake-voice VOICE replaces the microphone with `say -v VOICE -o file` output
(written to a temp file, never played) streamed through the same capture,
silence-detection and trimming code, so the recorder can be tested without a
person and the synthetic comparison set is produced by the same tool.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import queue
import re
import select
import subprocess
import sys
import tempfile
import time
import wave
import zlib
from dataclasses import dataclass
from pathlib import Path

import numpy as np

SR = 16000
BLOCK = 480  # 30 ms
DEFAULT_ROOT = Path.home() / ".cache/agent-harbor/voice-poc/recordings"


# --------------------------------------------------------------------------- prompts


@dataclass
class Prompt:
    kind: str
    text: str  # "[pause]" marks a deliberate pause; shown as "..."
    style: str = "normal"
    name: str | None = None
    hint: str = ""


STYLE_HINT = {
    "normal": "",
    "pause": "pause briefly after the name",
    "fast": "say it quickly, as you would when busy",
    "slow": "say it slowly and clearly",
    "quiet": "say it quietly, almost under your breath",
    "far": "lean back / speak from about an arm's length away",
    "casual": "casual, slightly mumbled",
    "short": "",
    "enroll": "read at your normal pace; about 10 seconds",
}


def positives(n: str) -> list[Prompt]:
    rows = [
        ("{N}, run the tests.", "normal"),
        ("{N}, what's the weather like tomorrow?", "normal"),
        ("{N}. [pause] What's the status of the build?", "pause"),
        ("{N}, open the last pull request.", "fast"),
        ("{N}, stop.", "short"),
        ("{N}, please summarize what changed since yesterday.", "slow"),
        ("{N}, can you check why CI failed?", "quiet"),
        ("{N}, commit and push.", "casual"),
        ("{N}. [pause] Run the linter on the voice crate.", "pause"),
        ("{N}, cancel that.", "far"),
        ("{N}, read me the last error message.", "fast"),
    ]
    return [Prompt("positive", t.replace("{N}", n), s, n.lower()) for t, s in rows]


NEAR_MISSES = {
    "harbor": [
        ("Harper, can you pass me that cable?", "rhyme, utterance-initial"),
        ("Hardware is the bottleneck here.", "shared onset"),
        ("Harvard accepted her application.", "shared onset"),
        ("Arbor Day is next week.", "rhyme, utterance-initial"),
        ("Harbinger of bad news, that one.", "shared onset"),
        ("Barber shop is closed today.", "rhyme"),
        ("Let's meet at the harbor after lunch.", "name mid-sentence"),
        ("We sailed into the harbour at dawn.", "name mid-sentence"),
        ("I think the harbor is beautiful tonight.", "name mid-sentence"),
        ("Honestly, harbor seals are my favourite animal.", "name after a filler word"),
        ("Harder than it looks, honestly.", "shared onset"),
    ],
    "jarvis": [
        ("Jars of jam are on the shelf.", "shared onset"),
        ("Travis, can you pass me that cable?", "rhyme, utterance-initial"),
        ("Marvin, are you coming tonight?", "rhyme, utterance-initial"),
        ("I watched the movie where Jarvis runs the suit.", "name mid-sentence"),
        ("Tell Jarvis the meeting moved.", "name mid-sentence"),
        ("Service is slow today.", "partial rhyme"),
    ],
}


def near_misses(n: str) -> list[Prompt]:
    key = n.lower()
    rows = NEAR_MISSES.get(key)
    if rows is None:
        # Generic set for any other name: the name not at the start.
        rows = [
            (f"I was talking to {n} yesterday.", "name mid-sentence"),
            (f"Did you hear what {n} said?", "name mid-sentence"),
            (f"The thing about {n} is that it never stops.", "name mid-sentence"),
            (f"Honestly, {n} again?", "name after a filler word"),
        ]
    return [Prompt("near_miss", t, "normal", key, h) for t, h in rows]


NEUTRAL = [
    "Can you hand me the charger?",
    "I'll be there in five minutes.",
    "The meeting moved to Thursday afternoon.",
    "Let's order pizza tonight.",
    "This function returns a list of strings.",
    "Turn left at the next traffic light.",
    "Did anyone see my keys?",
    "We should refactor the parser before the release.",
    "It's raining again, unfortunately.",
    "Run the tests and tell me what broke.",
    "Okay, sounds good, talk to you later.",
]

ENROLL = [
    "The quick brown fox jumps over the lazy dog, while the patient developer reads the "
    "build log line by line, looking for the one warning that explains everything.",
    "On weekday mornings I usually check my messages, review a few pull requests, and then "
    "spend the rest of the day writing code, running tests, and fixing whatever broke overnight.",
    "Please remember my voice: I speak at my normal pace, sometimes a little faster when I'm "
    "excited, and I'd like the assistant to answer only when I'm the one talking to it.",
]

REFERENCE = [
    ("Hey Jarvis, what's the weather like tomorrow?", "hey"),
    ("Hey Jarvis, turn off the lights.", "hey"),
    ("Hey Jarvis. [pause] Set a timer for ten minutes.", "hey"),
    ("Jarvis, run the tests.", "normal"),
    ("Jarvis, what time is it?", "normal"),
]

SECTIONS = ["positive", "near_miss", "neutral", "enroll", "reference", "impostor"]


def build_prompts(name: str, sections: list[str]) -> list[tuple[str, Prompt]]:
    out: list[tuple[str, Prompt]] = []

    def add(group: str, ps: list[Prompt]):
        for i, p in enumerate(ps, 1):
            out.append((f"{group}-{i:02d}", p))

    if "positive" in sections:
        add("positive", positives(name))
    if "near_miss" in sections:
        add("near_miss", near_misses(name))
    if "neutral" in sections:
        add("neutral", [Prompt("neutral", t) for t in NEUTRAL])
    if "enroll" in sections:
        add("enroll", [Prompt("enroll", t, "enroll") for t in ENROLL])
    if "reference" in sections:
        add("reference", [Prompt("positive", t, s, "jarvis", "openWakeWord reference") for t, s in REFERENCE])
    if "impostor" in sections:
        # A short mixed set for a second person: enough for impostor scores
        # (speaker ID) and extra wake-word trials, without the full session.
        ps = positives(name)[:5] + near_misses(name)[:3] + [Prompt("neutral", t) for t in NEUTRAL[:3]]
        add("impostor", ps)
    return out


def display(text: str) -> str:
    return text.replace(" [pause]", "...").replace("[pause]", "...")


# --------------------------------------------------------------------------- audio sources


class MicSource:
    """Microphone via PortAudio (sounddevice). Opens at 16 kHz; if the device
    refuses, opens at its native rate and resamples."""

    def __init__(self, device):
        import sounddevice as sd

        self.sd = sd
        self.device = device
        self.q: queue.Queue = queue.Queue()
        self.rate = SR
        try:
            sd.check_input_settings(device=device, samplerate=SR, channels=1, dtype="float32")
        except Exception:
            info = sd.query_devices(device, "input")
            self.rate = int(info["default_samplerate"])
        self.stream = None

    def start(self):
        def cb(indata, frames, t, status):
            self.q.put(indata[:, 0].copy())

        self.q = queue.Queue()
        self.stream = self.sd.InputStream(
            device=self.device, samplerate=self.rate, channels=1, dtype="float32",
            blocksize=int(self.rate * BLOCK / SR), callback=cb,
        )
        self.stream.start()

    def read(self, timeout=1.0) -> np.ndarray | None:
        try:
            x = self.q.get(timeout=timeout)
        except queue.Empty:
            return None
        if self.rate != SR:
            x = resample(x, self.rate, SR)
        return x

    def stop(self):
        if self.stream is not None:
            self.stream.stop()
            self.stream.close()
            self.stream = None


def resample(x: np.ndarray, sr_in: int, sr_out: int) -> np.ndarray:
    n_out = int(round(len(x) * sr_out / sr_in))
    if n_out == 0:
        return np.zeros(0, np.float32)
    # Good enough for 44.1/48 kHz -> 16 kHz speech: short low-pass then interpolate.
    if sr_out < sr_in:
        k = int(sr_in / sr_out) * 4 + 1
        h = np.sinc(np.linspace(-(k // 2), k // 2, k) * sr_out / sr_in) * np.hamming(k)
        x = np.convolve(x, h / h.sum(), mode="same")
    t = np.arange(n_out) * (sr_in / sr_out)
    return np.interp(t, np.arange(len(x)), x).astype(np.float32)


SAY_RATE = {"fast": 230, "slow": 135, "casual": 205}
SAY_GAIN = {"quiet": 0.18, "far": 0.3}


class FakeSource:
    """Plays `say -o` output (file only) into the capture loop in real-time-sized
    blocks, with leading/trailing silence and optional background noise, the way
    a microphone would deliver it."""

    def __init__(self, voice: str, noise_db: float, realtime: bool, seed: int = 0):
        self.voice = voice
        self.noise = 10 ** (noise_db / 20) if noise_db > -120 else 0.0
        self.realtime = realtime
        self.rng = np.random.default_rng(seed)
        self.buf = np.zeros(0, np.float32)
        self.pos = 0
        self.rate = SR

    def prepare(self, p: Prompt):
        text = p.text.replace("[pause]", "[[slnc 650]]")
        args = ["say", "-v", self.voice]
        if p.style in SAY_RATE:
            args += ["-r", str(SAY_RATE[p.style])]
        with tempfile.TemporaryDirectory() as td:
            f = Path(td) / "say.wav"
            subprocess.run(args + ["-o", str(f), "--file-format=WAVE", "--data-format=LEI16@16000", text], check=True)
            speech = read_wav(f)
        speech = speech * SAY_GAIN.get(p.style, 1.0)
        lead = np.zeros(int(SR * self.rng.uniform(0.4, 0.9)), np.float32)
        tail = np.zeros(int(SR * 3.0), np.float32)
        x = np.concatenate([lead, speech, tail])
        if self.noise:
            x = x + self.rng.normal(0, self.noise, len(x)).astype(np.float32)
        self.buf = x.astype(np.float32)
        self.pos = 0

    def start(self):
        self.pos = 0

    def read(self, timeout=1.0):
        if self.pos >= len(self.buf):
            return None
        x = self.buf[self.pos : self.pos + BLOCK]
        self.pos += BLOCK
        if self.realtime:
            time.sleep(BLOCK / SR)
        return x

    def stop(self):
        pass


# --------------------------------------------------------------------------- capture


def dbfs(x: np.ndarray) -> float:
    return 20 * np.log10(np.sqrt(np.mean(x.astype(np.float64) ** 2)) + 1e-9)


@dataclass
class Take:
    audio: np.ndarray
    reason: str  # "silence", "enter", "max", "eof"
    speech_db: float
    noise_db: float
    peak: float


def capture(src, stop_silence: float, max_seconds: float, interactive: bool) -> Take:
    """Records until `stop_silence` seconds of silence after speech, Enter, or
    `max_seconds`. Silence/speech is decided against a noise floor measured in
    the first 0.3 s (energy based, generous margins: this only decides when to
    stop and how to trim, the evaluation uses its own VAD)."""
    blocks: list[np.ndarray] = []
    levels: list[float] = []
    src.start()
    reason = "max"
    noise = None
    speech_start = None
    last_speech = None
    above = 0
    try:
        while True:
            x = src.read()
            if x is None:
                reason = "eof"
                break
            blocks.append(x)
            lv = dbfs(x)
            levels.append(lv)
            n = len(blocks)
            if noise is None:
                if n * BLOCK >= 0.3 * SR:
                    noise = min(min(levels), -45.0)
                continue
            on = max(noise + 12, -55)
            off = max(noise + 7, -60)
            if lv > on:
                above += 1
                if above >= 3 and speech_start is None:
                    speech_start = n - 3
                    if interactive:
                        print("   ...hearing you", flush=True)
            else:
                above = 0
            if lv > off and speech_start is not None:
                last_speech = n
            if speech_start is not None and last_speech is not None and (n - last_speech) * BLOCK >= stop_silence * SR:
                reason = "silence"
                break
            if n * BLOCK >= max_seconds * SR:
                reason = "max"
                break
            if interactive and select.select([sys.stdin], [], [], 0)[0]:
                sys.stdin.readline()
                reason = "enter"
                break
    finally:
        src.stop()

    audio = np.concatenate(blocks) if blocks else np.zeros(0, np.float32)
    if speech_start is None:
        return Take(audio, reason if reason != "silence" else "no-speech", -120.0, noise or -120.0, float(np.max(np.abs(audio), initial=0)))
    a = max(0, speech_start * BLOCK - int(0.3 * SR))
    b = min(len(audio), (last_speech or len(blocks)) * BLOCK + int(0.4 * SR))
    seg = audio[a:b]
    sp = np.array(levels[speech_start : last_speech or len(levels)])
    speech_db = float(np.percentile(sp, 90)) if len(sp) else -120.0
    return Take(seg, reason, speech_db, float(noise or -120), float(np.max(np.abs(seg), initial=0)))


def read_wav(path) -> np.ndarray:
    with wave.open(str(path)) as w:
        assert w.getsampwidth() == 2, path
        sr, ch = w.getframerate(), w.getnchannels()
        x = np.frombuffer(w.readframes(w.getnframes()), np.int16).astype(np.float32) / 32768
    if ch > 1:
        x = x.reshape(-1, ch).mean(axis=1)
    if sr != SR:
        x = resample(x, sr, SR)
    return x


def write_wav(path: Path, x: np.ndarray):
    y = (np.clip(x, -1, 1) * 32767).astype("<i2")
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(y.tobytes())


# --------------------------------------------------------------------------- manifest


def load_manifest(path: Path) -> dict[str, dict]:
    rows = {}
    if path.exists():
        for line in path.read_text().splitlines():
            if line.strip():
                r = json.loads(line)
                rows[r["file"]] = r
    return rows


def save_manifest(path: Path, rows: dict[str, dict]):
    tmp = path.with_suffix(".tmp")
    tmp.write_text("".join(json.dumps(r) + "\n" for r in rows.values()))
    tmp.replace(path)


# --------------------------------------------------------------------------- main


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--name", default="Harbor", help="wake name to prompt for (default Harbor)")
    ap.add_argument("--session", default=None, help="session name (default: date-time); reuse it to resume or add a speaker")
    ap.add_argument("--out", default=None, help="output directory (default ~/.cache/agent-harbor/voice-poc/recordings/<session>)")
    ap.add_argument("--speaker", default="user", help="speaker label: 'user' for you, anything else is an impostor (default user)")
    ap.add_argument("--sections", default="positive,near_miss,neutral,enroll,reference",
                    help=f"comma list from {','.join(SECTIONS)} (default: all but impostor; "
                         "use --sections impostor for a second person)")
    ap.add_argument("--redo", action="store_true", help="re-record prompts that already have a take")
    ap.add_argument("--device", default=None, help="input device index or name (see --list-devices)")
    ap.add_argument("--list-devices", action="store_true")
    ap.add_argument("--stop-silence", type=float, default=1.3, help="seconds of silence that end a short take (default 1.3)")
    ap.add_argument("--fake-voice", default=None, help="no microphone: synthesize each prompt with `say -v VOICE -o` (file only)")
    ap.add_argument("--fake-noise-db", type=float, default=-60, help="background noise added in fake mode, dBFS (default -60)")
    ap.add_argument("--fake-realtime", action="store_true", help="feed fake audio at real-time speed")
    ap.add_argument("--auto", action="store_true", help="keep every take without asking (for fake mode / scripting)")
    args = ap.parse_args()

    if args.list_devices:
        import sounddevice as sd

        print(sd.query_devices())
        return

    session = args.session or dt.datetime.now().strftime("%Y%m%d-%H%M%S")
    out = Path(args.out) if args.out else DEFAULT_ROOT / session
    out.mkdir(parents=True, exist_ok=True)
    mpath = out / "manifest.jsonl"
    rows = load_manifest(mpath)
    sections = [s.strip() for s in args.sections.split(",") if s.strip()]
    bad = [s for s in sections if s not in SECTIONS]
    if bad:
        sys.exit(f"unknown section(s): {bad}")
    prompts = build_prompts(args.name, sections)
    interactive = not args.auto
    speaker = re.sub(r"[^A-Za-z0-9_.-]+", "_", args.speaker)

    if args.fake_voice:
        src = FakeSource(args.fake_voice, args.fake_noise_db, args.fake_realtime, seed=zlib.crc32(args.fake_voice.encode()))
    else:
        dev = int(args.device) if args.device and args.device.isdigit() else args.device
        src = MicSource(dev)
        import sounddevice as sd

        info = sd.query_devices(dev, "input")
        print(f"Microphone: {info['name']} (capturing at {src.rate} Hz, saved as 16 kHz mono)")

    if interactive:
        print(f"""
Recording session '{session}' -> {out}
Speaker: {speaker}   Wake name: {args.name}   Prompts: {len(prompts)}

For each prompt: press Enter, wait for "Recording", then read the prompt aloud.
Recording stops by itself after about {args.stop_silence:.1f} s of silence (Enter stops it too).
Afterwards: Enter = keep, r = retake, l = listen, s = skip, q = quit.
Talk the way you would to an assistant across the desk. "..." means a short pause.
""")

    kept = 0
    for i, (pid, p) in enumerate(prompts, 1):
        fname = f"{speaker}-{pid}.wav"
        if fname in rows and not args.redo:
            continue
        is_enroll = p.kind == "enroll"
        stop_sil = 2.0 if is_enroll else args.stop_silence
        max_s = 30.0 if is_enroll else 9.0
        hint = p.hint or STYLE_HINT.get(p.style, "")
        while True:
            if interactive:
                print(f"[{i}/{len(prompts)}] {p.kind}{'  (' + hint + ')' if hint else ''}")
                print(f"   \033[1m{display(p.text)}\033[0m")
                ans = input("   Enter to record (s = skip, q = quit) > ").strip().lower()
                if ans == "q":
                    print(f"Stopped. {kept} new take(s) in {out}")
                    return
                if ans == "s":
                    break
                print("   Recording - speak now", flush=True)
            if isinstance(src, FakeSource):
                src.prepare(p)
            take = capture(src, stop_sil, max_s, interactive)
            dur = len(take.audio) / SR
            warn = []
            if take.reason == "no-speech" or take.speech_db < -100:
                warn.append("no speech detected")
            if take.peak == 0.0 and not isinstance(src, FakeSource):
                warn.append("the microphone delivers digital silence: allow microphone access for this terminal app "
                            "(System Settings > Privacy & Security > Microphone) and restart it")
            if take.peak > 0.99:
                warn.append("clipped - move back a little")
            if take.reason == "max":
                warn.append(f"hit the {max_s:.0f} s limit")
            if -100 < take.speech_db < -45:
                warn.append("very quiet")
            if is_enroll and dur < 6:
                warn.append("short for an enrollment passage")
            status = f"{dur:.1f} s, speech {take.speech_db:.0f} dBFS, noise {take.noise_db:.0f} dBFS, stop: {take.reason}"
            if not interactive:
                print(f"{fname}: {status}{' WARN ' + '; '.join(warn) if warn else ''}")
                choice = "" if "no speech detected" not in warn else "s"
            else:
                print(f"   {status}" + (f"\n   \033[33m! {'; '.join(warn)}\033[0m" if warn else ""))
                nothing = "no speech detected" in warn
                menu = "Enter = retake, k = keep anyway" if nothing else "Enter = keep, r = retake"
                choice = input(f"   {menu}, l = listen, s = skip > ").strip().lower()
                if nothing:
                    choice = {"": "r", "k": ""}.get(choice, choice)
                while choice == "l":
                    with tempfile.NamedTemporaryFile(suffix=".wav", delete=False) as tf:
                        write_wav(Path(tf.name), take.audio)
                    subprocess.run(["afplay", tf.name])
                    os.unlink(tf.name)
                    choice = input("   Enter = keep, r = retake, l = listen, s = skip > ").strip().lower()
            if choice == "q":
                print(f"Stopped. {kept} new take(s) in {out}")
                return
            if choice == "r":
                continue
            if choice == "s":
                break
            write_wav(out / fname, take.audio)
            rows[fname] = {
                "file": fname, "speaker": speaker, "kind": p.kind, "name": p.name, "style": p.style,
                "text": display(p.text), "id": pid,
                "source": f"say:{args.fake_voice}" if args.fake_voice else "mic",
                "stop": take.reason, "dur": round(dur, 2),
            }
            save_manifest(mpath, rows)
            kept += 1
            break

    print(f"Done: {kept} new take(s); {len(rows)} in {mpath}")
    if interactive:
        print(f"Evaluate with:  ./evaluate.sh {out}")


if __name__ == "__main__":
    main()
