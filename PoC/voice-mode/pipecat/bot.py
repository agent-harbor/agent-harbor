# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Pipecat voice-conversation prototype (see README.md).

Live mode (default): Mac microphone -> Silero VAD + Smart Turn v3 -> MLX Whisper
-> OpenAI-compatible brain (streaming) -> Kokoro TTS -> speakers, with barge-in.

File mode (--file): the same pipeline, but the "microphone" is one or more WAV
files fed in real time and the "speakers" are a WAV file, so it runs silently
and prints per-turn latencies. Normally started through ./run.sh.
"""

import argparse
import asyncio
import os
import resource
import sys
import time
import wave
from pathlib import Path

import numpy as np
from loguru import logger

STARTED = time.time()
CACHE = Path(os.environ.get("VOICE_POC_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/pipecat"))

STT_MODELS = {
    # MLX Whisper checkpoints, all from mlx-community on Hugging Face.
    "turbo": "mlx-community/whisper-large-v3-turbo",
    "turbo-q4": "mlx-community/whisper-large-v3-turbo-q4",
    "small": "mlx-community/whisper-small-mlx",
    "distil": "mlx-community/distil-whisper-large-v3",
    "tiny": "mlx-community/whisper-tiny",
}

IN_RATE = 16000  # Silero VAD, Smart Turn and Whisper all want 16 kHz
OUT_RATE = 24000  # Kokoro's native rate; avoids resampling on the way out

SYSTEM_PROMPT = (
    "You are a voice assistant in a spoken conversation. Answer in one to three "
    "short, natural sentences. No Markdown, lists or code; everything you write "
    "is read aloud."
)


def parse_args():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--brain-url", default=os.environ.get("BRAIN_URL", "http://127.0.0.1:8787/v1"),
                    help="OpenAI-compatible base URL (env BRAIN_URL)")
    ap.add_argument("--stt", default=os.environ.get("STT_MODEL", "small"),
                    help=f"MLX Whisper model: one of {', '.join(STT_MODELS)} or a HF repo id (env STT_MODEL)")
    ap.add_argument("--tts", choices=["pocket", "kokoro"], default=os.environ.get("TTS_ENGINE", "pocket"),
                    help="pocket = Kyutai Pocket TTS (streams, ~60 ms to first audio); "
                         "kokoro = Kokoro-82M ONNX (whole sentence at a time, ~0.6-1.2 s) (env TTS_ENGINE)")
    ap.add_argument("--voice", default=os.environ.get("TTS_VOICE"),
                    help="voice name (pocket default: alba; kokoro default: af_heart) (env TTS_VOICE)")
    ap.add_argument("--speed", type=float, default=float(os.environ.get("TTS_SPEED", "1.0")), help="Kokoro only")
    ap.add_argument("--vad-stop-secs", type=float, default=0.2,
                    help="silence before Silero reports a pause and Smart Turn is consulted (default 0.2)")
    ap.add_argument("--half-duplex", action="store_true",
                    help="ignore the microphone while the bot talks (no barge-in). For speakers without "
                         "headphones: there is no echo cancellation, so otherwise the bot hears itself")
    ap.add_argument("--input-device", type=int, default=None, help="PyAudio input device index")
    ap.add_argument("--output-device", type=int, default=None, help="PyAudio output device index")
    ap.add_argument("--list-devices", action="store_true", help="print audio devices and exit")
    ap.add_argument("--quiet", action="store_true",
                    help="no live event timeline; only the per-turn summary")
    ap.add_argument("--file", action="append", default=[], metavar="WAV",
                    help="test mode: feed this WAV as the user's speech (repeatable, one per turn)")
    ap.add_argument("--out", default=None, metavar="WAV", help="test mode: where to write the bot's audio")
    ap.add_argument("--barge-in-after", type=float, default=None, metavar="SECS",
                    help="test mode: start each following file this many seconds after the bot starts "
                         "talking, instead of after it finishes (exercises interruptions)")
    ap.add_argument("-v", "--verbose", action="store_true", help="debug logging")
    return ap.parse_args()


def list_devices():
    import pyaudio

    pa = pyaudio.PyAudio()
    for i in range(pa.get_device_count()):
        d = pa.get_device_info_by_index(i)
        print(f"{i:3d}  in={d['maxInputChannels']} out={d['maxOutputChannels']}  {d['name']}")
    pa.terminate()


def peak_rss_mib() -> float:
    # ru_maxrss is bytes on macOS, KiB on Linux.
    rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return rss / (1024 * 1024) if sys.platform == "darwin" else rss / 1024


# --------------------------------------------------------------------------
# Latency bookkeeping
# --------------------------------------------------------------------------


def make_latency_observer(stats):
    from pipecat.frames.frames import (
        BotStartedSpeakingFrame,
        BotStoppedSpeakingFrame,
        InterruptionFrame,
        LLMFullResponseEndFrame,
        LLMTextFrame,
        TranscriptionFrame,
        TTSAudioRawFrame,
        UserStartedSpeakingFrame,
        UserStoppedSpeakingFrame,
        VADUserStartedSpeakingFrame,
        VADUserStoppedSpeakingFrame,
    )
    from pipecat.observers.base_observer import BaseObserver, FramePushed
    from pipecat.processors.frame_processor import FrameDirection

    class LatencyObserver(BaseObserver):
        """Timestamps the first frame of each kind per user turn and prints a summary line."""

        def __init__(self):
            super().__init__(observe_every_push=False)
            self.turns = stats["turns"]
            self.cur = None
            self.speaking_turn = None  # the turn whose reply is currently audible
            self.speech_start = None  # when the VAD last heard speech begin
            self.reply_text = ""

        def _new_turn(self):
            self.cur = {}
            self.turns.append(self.cur)

        def _event(self, now, what):
            """Print one timeline line the moment it happens (--quiet turns it off)."""
            if stats.get("quiet"):
                return
            start = self.speech_start or now
            eos = self.cur.get("eos") if self.cur else None
            after = f"{now - eos:+6.2f}" if eos is not None and now >= eos else "      "
            clock = time.strftime("%H:%M:%S", time.localtime(now)) + f".{int(now * 100) % 100:02d}"
            print(f"  {clock}  {now - start:+6.2f}s {after}  {what}", flush=True)

        async def on_push_frame(self, data: FramePushed):
            # VAD, user-turn and bot-speaking frames are broadcast both ways;
            # count each event once.
            if data.direction != FrameDirection.DOWNSTREAM:
                return
            f = data.frame
            now = time.time()
            if isinstance(f, VADUserStartedSpeakingFrame):
                if self.speech_start is None or (self.cur and "turn_end" in self.cur):
                    self.speech_start = now
                    print("", flush=True)
                self._event(now, "speech detected (VAD)")
            elif isinstance(f, InterruptionFrame):
                if self.speaking_turn is not None:
                    self.speaking_turn.setdefault("interrupted_at", now)
                    self._event(now, "interrupted: the bot stops talking")
            elif isinstance(f, UserStartedSpeakingFrame):
                self._new_turn()
                self.cur["user_started"] = now
                self.reply_text = ""
            elif self.cur is None:
                pass
            elif isinstance(f, VADUserStoppedSpeakingFrame):
                # Each pause inside a turn restarts the clock: the last one is the real end of speech.
                self.cur["eos"] = f.timestamp - f.stop_secs
                for k in ("transcript", "turn_end"):
                    self.cur.pop(k, None)
                self._event(now, f"pause ({f.stop_secs:.1f}s of silence): transcribing + end-of-turn check")
            elif isinstance(f, TranscriptionFrame):
                self.cur.setdefault("transcript", now)
                self.cur["text"] = (self.cur.get("text", "") + " " + f.text).strip()
                self._event(now, f"heard: {f.text.strip()!r}")
            elif isinstance(f, UserStoppedSpeakingFrame):
                self.cur.setdefault("turn_end", now)
                self._event(now, "turn complete -> asking the brain")
            elif isinstance(f, LLMTextFrame):
                if "llm_first" not in self.cur:
                    self._event(now, f"brain's first words: {f.text!r}")
                self.cur.setdefault("llm_first", now)
                self.reply_text += f.text
            elif isinstance(f, LLMFullResponseEndFrame):
                if self.reply_text.strip():
                    self._event(now, f"brain done: {self.reply_text.strip()[:160]!r}")
            elif isinstance(f, TTSAudioRawFrame):
                if "tts_first" not in self.cur:
                    self._event(now, "voice audio ready")
                self.cur.setdefault("tts_first", now)
            elif isinstance(f, BotStartedSpeakingFrame):
                self.speaking_turn = self.cur
                if "bot_started" not in self.cur:
                    self._event(now, "speaking")
                    self.cur["bot_started"] = now
                    print_turn(len(self.turns), self.cur, stats.get("true_eos"))
                    stats["on_bot_started"] and stats["on_bot_started"]()
            elif isinstance(f, BotStoppedSpeakingFrame):
                if self.speaking_turn is not None:
                    self.speaking_turn.setdefault("bot_stopped", now)
                    self._event(now, "finished speaking")
                self.speaking_turn = None
                stats["on_bot_stopped"] and stats["on_bot_stopped"]()

    return LatencyObserver()


def ms(a, b):
    return f"{(b - a) * 1000:6.0f}" if a is not None and b is not None else "     -"


def print_turn(n, t, true_eos=None):
    eos = t.get("eos")
    line = (f"[turn {n}] heard: {t.get('text', '')!r}\n"
            f"          from end of speech (ms): transcript {ms(eos, t.get('transcript'))} | "
            f"turn end {ms(eos, t.get('turn_end'))} | first LLM token {ms(eos, t.get('llm_first'))} | "
            f"first TTS audio {ms(eos, t.get('tts_first'))} | bot speaking {ms(eos, t.get('bot_started'))}")
    if true_eos and true_eos.get(n) and eos:
        line += f"\n          (VAD end of speech vs. file's last voiced sample: {ms(true_eos[n], eos).strip()} ms)"
    print(line, flush=True)


# --------------------------------------------------------------------------
# File-backed transport for the silent test mode
# --------------------------------------------------------------------------


def load_wav_16k_mono(path) -> np.ndarray:
    import soxr

    with wave.open(str(path), "rb") as w:
        if w.getsampwidth() != 2:
            raise SystemExit(f"{path}: need 16-bit PCM")
        sr, ch = w.getframerate(), w.getnchannels()
        pcm = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)
    if ch > 1:
        pcm = pcm.reshape(-1, ch).mean(axis=1).astype(np.int16)
    if sr != IN_RATE:
        pcm = soxr.resample(pcm, sr, IN_RATE).astype(np.int16)
    return pcm


def voiced_span(pcm: np.ndarray) -> tuple[int, int]:
    """First and one-past-last sample of the 20 ms windows that carry speech energy."""
    win = IN_RATE // 50
    n = len(pcm) // win
    if n == 0:
        return 0, len(pcm)
    rms = np.sqrt((pcm[: n * win].astype(np.float32).reshape(n, win) ** 2).mean(axis=1))
    voiced = np.nonzero(rms > 300)[0]
    return (int(voiced[0] * win), int((voiced[-1] + 1) * win)) if len(voiced) else (0, len(pcm))


def make_file_transport(files, stats, barge_in_after, on_done):
    from pipecat.frames.frames import InputAudioRawFrame, OutputAudioRawFrame, StartFrame
    from pipecat.transports.base_input import BaseInputTransport
    from pipecat.transports.base_output import BaseOutputTransport
    from pipecat.transports.base_transport import BaseTransport, TransportParams

    params = TransportParams(audio_in_enabled=True, audio_in_sample_rate=IN_RATE,
                             audio_out_enabled=True, audio_out_sample_rate=OUT_RATE)
    clips = [load_wav_16k_mono(f) for f in files]
    chunk = IN_RATE // 50  # 20 ms, like the PyAudio callback
    stats["true_eos"] = {}
    stats["out_pcm"] = bytearray()
    bot_started = asyncio.Event()
    bot_stopped = asyncio.Event()
    stats["on_bot_started"] = bot_started.set
    stats["on_bot_stopped"] = bot_stopped.set

    class FileInput(BaseInputTransport):
        async def start(self, frame: StartFrame):
            await super().start(frame)
            await self.set_transport_ready(frame)
            self._feeder = self.create_task(self._feed())

        async def _feed(self):
            t0 = time.monotonic()
            sent = 0  # samples pushed so far; paces the feed at real time

            async def push(pcm):
                nonlocal sent
                for i in range(0, len(pcm), chunk):
                    piece = pcm[i:i + chunk]
                    if len(piece) < chunk:
                        piece = np.pad(piece, (0, chunk - len(piece)))
                    await self.push_audio_frame(InputAudioRawFrame(
                        audio=piece.tobytes(), sample_rate=IN_RATE, num_channels=1))
                    sent += chunk
                    delay = t0 + sent / IN_RATE - time.monotonic()
                    if delay > 0:
                        await asyncio.sleep(delay)

            silence = np.zeros(chunk, dtype=np.int16)

            async def silence_until(event, timeout):
                end = time.monotonic() + timeout
                while not event.is_set() and time.monotonic() < end:
                    await push(silence)

            await push(np.zeros(IN_RATE // 2, dtype=np.int16))  # 0.5 s lead-in
            for n, clip in enumerate(clips, start=1):
                bot_started.clear()
                bot_stopped.clear()
                onset, cut = voiced_span(clip)
                await push(clip[:onset])
                if n > 1 and barge_in_after is not None:
                    stats["barge_in_sent"] = time.time()
                await push(clip[onset:cut])
                stats["true_eos"][n] = time.time()
                await push(clip[cut:])
                await silence_until(bot_started, 30)
                if n < len(clips) and barge_in_after is not None:
                    end = time.monotonic() + barge_in_after
                    while time.monotonic() < end:
                        await push(silence)
                    continue
                await silence_until(bot_stopped, 60)
                await push(np.zeros(IN_RATE // 2, dtype=np.int16))
            await on_done()

    class FileOutput(BaseOutputTransport):
        async def start(self, frame: StartFrame):
            await super().start(frame)
            await self.set_transport_ready(frame)

        async def write_audio_frame(self, frame: OutputAudioRawFrame) -> bool:
            stats["out_pcm"] += frame.audio
            # Behave like a speaker: playback takes as long as the audio lasts.
            await asyncio.sleep(len(frame.audio) / (2 * frame.sample_rate * frame.num_channels))
            return True

    class FileTransport(BaseTransport):
        def __init__(self):
            super().__init__()
            self._in = FileInput(params)
            self._out = FileOutput(params)

        def input(self):
            return self._in

        def output(self):
            return self._out

    return FileTransport()


# --------------------------------------------------------------------------
# Segment-aware end of turn
# --------------------------------------------------------------------------


def make_segment_aware_stt_and_stop(stt_settings, ttfs_p99_latency):
    """Whisper STT + Smart Turn stop strategy that never ends a turn on a stale transcript.

    Whisper here is segmented: each VAD pause queues one segment and yields at
    most one transcript. Stock Pipecat 1.12 ends the turn when Smart Turn says
    COMPLETE and *a* finalized transcript exists, but the transcript of segment
    N can land after segment N+1 began, which makes it count for segment N+1
    too. With a mid-sentence pause ("In one sentence, [pause] what is ...") the
    turn then ends before the last words are transcribed, and the late words
    open a second turn that interrupts the first reply. Here the STT marks the
    end of every segment (also empty ones), and the stop strategy waits until
    every segment queued so far has been transcribed.
    """
    from dataclasses import dataclass

    from pipecat.frames.frames import ControlFrame, VADUserStoppedSpeakingFrame
    from pipecat.services.whisper.stt import WhisperSTTServiceMLX
    from pipecat.audio.turn.smart_turn.local_smart_turn_v3 import LocalSmartTurnAnalyzerV3
    from pipecat.turns.user_stop import TurnAnalyzerUserTurnStopStrategy

    @dataclass
    class STTSegmentDoneFrame(ControlFrame):
        """Ordered after the segment's TranscriptionFrame, if there was one."""

    class SegmentedWhisperMLX(WhisperSTTServiceMLX):
        async def run_stt(self, audio):
            async for frame in super().run_stt(audio):
                yield frame
            yield STTSegmentDoneFrame()

    class SegmentAwareTurnStop(TurnAnalyzerUserTurnStopStrategy):
        def __init__(self, **kwargs):
            super().__init__(**kwargs)
            self._segments_pending = 0

        async def process_frame(self, frame):
            if isinstance(frame, VADUserStoppedSpeakingFrame):
                self._segments_pending += 1
            elif isinstance(frame, STTSegmentDoneFrame):
                self._segments_pending = max(0, self._segments_pending - 1)
                if self._segments_pending == 0:
                    await self._maybe_trigger_user_turn_stopped()
            return await super().process_frame(frame)

        async def _maybe_trigger_user_turn_stopped(self):
            # The STT safety-net timeout still wins if Whisper is very slow.
            if self._segments_pending > 0 and not self._timeout_expired:
                return
            await super()._maybe_trigger_user_turn_stopped()

    stt = SegmentedWhisperMLX(settings=stt_settings, ttfs_p99_latency=ttfs_p99_latency)
    stop = SegmentAwareTurnStop(turn_analyzer=LocalSmartTurnAnalyzerV3())
    return stt, stop


# --------------------------------------------------------------------------
# Pipeline
# --------------------------------------------------------------------------


def kokoro_files():
    d = CACHE / "models/kokoro"
    return d / "kokoro-v1.0.onnx", d / "voices-v1.0.bin"


def warm_up(stt_model: str, tts, engine: str):
    """Load the Whisper weights and run the TTS once so the first turn isn't slow."""
    import mlx_whisper

    t = time.time()
    mlx_whisper.transcribe(np.zeros(IN_RATE, dtype=np.float32), path_or_hf_repo=stt_model, language="en")
    logger.info(f"MLX Whisper {stt_model} warm in {time.time() - t:.1f}s")
    t = time.time()
    if engine == "kokoro":
        tts._kokoro.create("Ready.", voice=tts._settings.voice, lang="en-us")
    else:
        for _ in tts._model.generate_audio_stream(tts._voice_state, "Ready.", copy_state=True):
            pass
    logger.info(f"{engine} TTS warm in {time.time() - t:.1f}s")


def make_tts(args):
    if args.tts == "kokoro":
        from pipecat.services.kokoro.tts import KokoroTTSService

        model_path, voices_path = kokoro_files()
        return KokoroTTSService(
            model_path=str(model_path),
            voices_path=str(voices_path),
            settings=KokoroTTSService.Settings(voice=args.voice or "af_heart", speed=args.speed),
        )
    from pipecat.services.pocket_tts.tts import PocketTTSService

    return PocketTTSService(settings=PocketTTSService.Settings(voice=args.voice or "alba"))


async def main():
    args = parse_args()
    if args.list_devices:
        list_devices()
        return

    logger.remove()
    logger.add(sys.stderr, level="DEBUG" if args.verbose else "INFO")

    from pipecat.audio.vad.silero import SileroVADAnalyzer
    from pipecat.audio.vad.vad_analyzer import VADParams
    from pipecat.frames.frames import EndFrame
    from pipecat.pipeline.pipeline import Pipeline
    from pipecat.pipeline.worker import PipelineParams, PipelineWorker
    from pipecat.workers.runner import WorkerRunner
    from pipecat.processors.aggregators.llm_context import LLMContext
    from pipecat.processors.aggregators.llm_response_universal import (
        LLMContextAggregatorPair,
        LLMUserAggregatorParams,
    )
    from pipecat.services.openai.llm import OpenAILLMService
    from pipecat.services.whisper.stt import WhisperSTTServiceMLX
    from pipecat.transcriptions.language import Language
    from pipecat.turns.user_mute import AlwaysUserMuteStrategy
    from pipecat.turns.user_start import TranscriptionUserTurnStartStrategy, VADUserTurnStartStrategy
    from pipecat.turns.user_turn_strategies import UserTurnStrategies

    stt_model = STT_MODELS.get(args.stt, args.stt)
    # ttfs_p99_latency bounds how long the end of a turn waits for Whisper's
    # transcript of the last segment. Local Whisper always delivers, and only
    # slowly when the GPU is busy, so a generous bound costs nothing normally
    # and avoids splitting a turn when it is slow.
    stt, stop_strategy = make_segment_aware_stt_and_stop(
        WhisperSTTServiceMLX.Settings(model=stt_model, language=Language.EN), ttfs_p99_latency=2.5)

    # The brain ignores the model name and, per the contract, everything but
    # the last user message; the system instruction only matters for other
    # OpenAI-compatible endpoints pointed at with --brain-url.
    llm = OpenAILLMService(
        api_key=os.environ.get("BRAIN_API_KEY", "unused"),
        base_url=args.brain_url,
        settings=OpenAILLMService.Settings(model="brain", system_instruction=SYSTEM_PROMPT),
    )

    tts = make_tts(args)

    # Default start strategies: VAD speech start (which is also what interrupts
    # the bot, i.e. barge-in) plus a late transcript as a fallback.
    turn_strategies = UserTurnStrategies(
        start=[VADUserTurnStartStrategy(), TranscriptionUserTurnStartStrategy()],
        stop=[stop_strategy],
    )
    mute = [AlwaysUserMuteStrategy()] if args.half_duplex else []

    context = LLMContext()
    aggregators = LLMContextAggregatorPair(
        context,
        user_params=LLMUserAggregatorParams(
            vad_analyzer=SileroVADAnalyzer(params=VADParams(stop_secs=args.vad_stop_secs)),
            user_turn_strategies=turn_strategies,
            user_mute_strategies=mute,
        ),
    )

    stats = {"turns": [], "on_bot_started": None, "on_bot_stopped": None, "quiet": args.quiet}
    task_holder = {}

    async def finish():
        await task_holder["task"].queue_frame(EndFrame())

    if args.file:
        transport = make_file_transport(args.file, stats, args.barge_in_after, finish)
    else:
        from pipecat.transports.local.audio import LocalAudioTransport, LocalAudioTransportParams

        transport = LocalAudioTransport(LocalAudioTransportParams(
            audio_in_enabled=True, audio_in_sample_rate=IN_RATE,
            audio_out_enabled=True, audio_out_sample_rate=OUT_RATE,
            input_device_index=args.input_device, output_device_index=args.output_device,
        ))

    warm_up(stt_model, tts, args.tts)

    pipeline = Pipeline([
        transport.input(),
        stt,
        aggregators.user(),
        llm,
        tts,
        transport.output(),
        aggregators.assistant(),
    ])
    task = PipelineWorker(
        pipeline,
        params=PipelineParams(audio_in_sample_rate=IN_RATE, audio_out_sample_rate=OUT_RATE, enable_metrics=True),
        observers=[make_latency_observer(stats)],
        idle_timeout_secs=None,
        enable_rtvi=False,
    )
    task_holder["task"] = task

    if not args.file:
        print(f"\n  Listening. Brain: {args.brain_url}  STT: {stt_model}  TTS: {args.tts}/{tts._settings.voice}"
              "\n  Speak normally; interrupt whenever you like. Ctrl-C to quit.\n", flush=True)

    runner = WorkerRunner(handle_sigint=not args.file)
    await runner.add_workers(task)
    try:
        await runner.run()
    finally:
        summarize(args, stats)


def summarize(args, stats):
    turns = stats["turns"]
    done = [t for t in turns if t.get("bot_started") and t.get("eos")]
    if done:
        def avg(k):
            return sum(t[k] - t["eos"] for t in done if k in t) / max(1, sum(k in t for t in done)) * 1000

        print(f"\nAverages over {len(done)} answered turn(s), ms from end of speech: "
              f"transcript {avg('transcript'):.0f}, turn end {avg('turn_end'):.0f}, "
              f"first LLM token {avg('llm_first'):.0f}, first TTS audio {avg('tts_first'):.0f}, "
              f"bot speaking {avg('bot_started'):.0f}")
    for n, t in enumerate(turns, start=1):
        if "interrupted_at" in t:
            stop = t.get("bot_stopped")
            sent = stats.get("barge_in_sent")
            src = f" {ms(sent, t['interrupted_at']).strip()} ms after the user started talking" if sent else ""
            extra = f"; its audio stopped {ms(t['interrupted_at'], stop).strip()} ms later" if stop else ""
            print(f"Turn {n}: bot reply was interrupted{src}{extra}")
    if args.file and "out_pcm" in stats:
        out = args.out or str(CACHE / "out/reply.wav")
        Path(out).parent.mkdir(parents=True, exist_ok=True)
        with wave.open(out, "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(OUT_RATE)
            w.writeframes(bytes(stats["out_pcm"]))
        print(f"Bot audio: {out} ({len(stats['out_pcm']) / 2 / OUT_RATE:.1f}s)")
    try:
        import mlx.core as mx

        mlx_peak = f", MLX peak {mx.get_peak_memory() / 2**20:.0f} MiB"
    except Exception:
        mlx_peak = ""
    ru = resource.getrusage(resource.RUSAGE_SELF)
    cpu = ru.ru_utime + ru.ru_stime
    wall = time.time() - STARTED
    print(f"Peak RSS: {peak_rss_mib():.0f} MiB{mlx_peak}; CPU {cpu:.1f} s over {wall:.1f} s wall "
          f"({100 * cpu / wall:.0f}% of one core, incl. model loading)")


if __name__ == "__main__":
    asyncio.run(main())
