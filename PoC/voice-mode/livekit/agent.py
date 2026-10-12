# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Agent Harbor voice-mode prototype on LiveKit Agents, fully local.

    python agent.py console         # local mic + speakers, no server (use headphones)
    python agent.py dev             # join rooms on a local `livekit-server --dev` (browser mode)
    python agent.py download-files  # fetch the Silero VAD and turn-detector models

Pipeline: Silero VAD -> mlx-whisper STT -> LiveKit turn detector -> brain (OpenAI-compatible,
BRAIN_URL) -> Kokoro TTS (mlx-audio). Interruptions (barge-in) are on.

Environment:
    BRAIN_URL       OpenAI-compatible base URL (default http://127.0.0.1:8787/v1)
    TURN_DETECTOR   multilingual (default) | en | audio | vad
    STT_MODEL       mlx-whisper repo (default mlx-community/whisper-small.en-mlx)
    TTS_VOICE       Kokoro voice (default af_heart)
    GREETING        spoken when a session starts; empty to disable
    GPU_WARMER      0 disables the GPU warm pings (see local_speech.GpuWarmer)
"""

from __future__ import annotations

import logging
import os
import time
from collections.abc import AsyncIterable

from livekit import rtc
from livekit.agents import (
    Agent,
    AgentServer,
    AgentSession,
    JobContext,
    JobProcess,
    ModelSettings,
    cli,
    llm,
    tts,
)
from livekit.plugins import openai, silero
from livekit.plugins.turn_detector.english import EnglishModel
from livekit.plugins.turn_detector.multilingual import MultilingualModel

from local_speech import ClauseTokenizer, GpuWarmer, KokoroTTS, WhisperSTT

logger = logging.getLogger("voice-poc")

BRAIN_URL = os.environ.get("BRAIN_URL", "http://127.0.0.1:8787/v1")
TURN_DETECTOR = os.environ.get("TURN_DETECTOR", "multilingual")
GREETING = os.environ.get("GREETING", "Hi, I'm listening.")
VAD_MIN_SILENCE = 0.4
NO_GPU_WARMER = os.environ.get("GPU_WARMER", "1") == "0"

INSTRUCTIONS = (
    "You are a voice assistant. Your replies are spoken aloud: keep them short and "
    "conversational, and never use Markdown, lists or emoji."
)


class TurnTimer:
    """Per-turn latency timeline, all in wall-clock seconds (time.time())."""

    def __init__(self) -> None:
        self.reset()
        self.history: list[dict[str, float | str]] = []

    def reset(self) -> None:
        self.speech_end: float | None = None
        self.transcript_at: float | None = None
        self.transcript = ""
        self.committed_at: float | None = None
        self.llm_first_at: float | None = None
        self.tts_first_at: float | None = None
        self.playout_at: float | None = None

    def report(self) -> dict[str, float | str] | None:
        if self.speech_end is None or self.playout_at is None:
            return None

        def ms(t: float | None) -> float:
            return float("nan") if t is None else round((t - self.speech_end) * 1000)

        row: dict[str, float | str] = {
            "transcript": self.transcript,
            "stt_ms": ms(self.transcript_at),
            "turn_commit_ms": ms(self.committed_at),
            "llm_first_token_ms": ms(self.llm_first_at),
            "tts_first_audio_ms": ms(self.tts_first_at),
            "playout_ms": ms(self.playout_at),
        }
        self.history.append(row)
        logger.info(
            "turn latency from end of speech: transcript %s ms | turn committed %s ms | "
            "first LLM token %s ms | first TTS audio %s ms | playout %s ms  (%r)",
            row["stt_ms"],
            row["turn_commit_ms"],
            row["llm_first_token_ms"],
            row["tts_first_audio_ms"],
            row["playout_ms"],
            self.transcript,
        )
        return row


class VoiceAgent(Agent):
    def __init__(self, timer: TurnTimer) -> None:
        super().__init__(instructions=INSTRUCTIONS)
        self.timer = timer

    async def on_user_turn_completed(
        self, turn_ctx: llm.ChatContext, new_message: llm.ChatMessage
    ) -> None:
        self.timer.committed_at = time.time()

    async def llm_node(
        self, chat_ctx: llm.ChatContext, tools: list[llm.Tool], model_settings: ModelSettings
    ) -> AsyncIterable[llm.ChatChunk | str]:
        chat_ctx = merge_trailing_user_messages(chat_ctx)
        self.timer.llm_first_at = self.timer.tts_first_at = None
        async for chunk in Agent.default.llm_node(self, chat_ctx, tools, model_settings):
            if self.timer.llm_first_at is None:
                delta = getattr(chunk, "delta", None)
                if isinstance(chunk, str) or (delta is not None and delta.content):
                    self.timer.llm_first_at = time.time()
            yield chunk

    async def tts_node(
        self, text: AsyncIterable[str], model_settings: ModelSettings
    ) -> AsyncIterable[rtc.AudioFrame]:
        async for frame in Agent.default.tts_node(self, text, model_settings):
            if self.timer.tts_first_at is None and self.timer.llm_first_at is not None:
                self.timer.tts_first_at = time.time()
            yield frame


def merge_trailing_user_messages(chat_ctx: llm.ChatContext) -> llm.ChatContext:
    """Fold consecutive trailing user messages into one.

    When the user resumes speaking after a turn was committed but before the agent replied,
    LiveKit cancels that reply and commits the continuation as a second user message. The
    brain only reads the last user message, so it must carry the whole utterance.
    """
    items = chat_ctx.items
    tail: list[llm.ChatMessage] = []
    for item in reversed(items):
        if getattr(item, "type", None) != "message":
            break
        if item.role == "user":
            tail.insert(0, item)
        elif item.role != "system":
            break
    if len(tail) < 2:
        return chat_ctx
    tail_ids = {m.id for m in tail}
    merged = llm.ChatMessage(
        role="user", content=[" ".join((m.text_content or "").strip() for m in tail)]
    )
    items = [i for i in chat_ctx.items if i.id not in tail_ids] + [merged]
    return llm.ChatContext(items)


def make_turn_detector(kind: str = TURN_DETECTOR):
    if kind == "en":
        return EnglishModel()
    if kind == "multilingual":
        return MultilingualModel()
    if kind == "audio":
        from livekit.agents.inference import TurnDetector

        return TurnDetector(version="v1-mini")
    if kind == "vad":
        return "vad"
    raise ValueError(f"unknown TURN_DETECTOR={kind!r}")


def load_vad():
    return silero.VAD.load(min_silence_duration=VAD_MIN_SILENCE)


def make_session(
    *, vad, stt: WhisperSTT, kokoro: KokoroTTS, turn_detector=None
) -> AgentSession:
    return AgentSession(
        vad=vad,
        stt=stt,
        llm=openai.LLM(model="brain", base_url=BRAIN_URL, api_key="unused"),
        # synthesise clause by clause, so audio starts before a long first sentence ends
        tts=tts.StreamAdapter(tts=kokoro, sentence_tokenizer=ClauseTokenizer()),
        turn_handling={
            "turn_detection": turn_detector if turn_detector is not None else make_turn_detector(),
            "endpointing": {"min_delay": 0.5, "max_delay": 3.0},
            # VAD-based barge-in: "adaptive" interruption detection is a LiveKit Cloud model.
            "interruption": {"enabled": True, "mode": "vad"},
            # The brain keeps the conversation in one agent session; speculative requests on
            # a not-yet-final transcript would leave stray user messages there.
            "preemptive_generation": {"enabled": False},
        },
        user_away_timeout=None,
    )


def attach_timer(session: AgentSession, timer: TurnTimer, warmer: GpuWarmer | None) -> None:
    @session.on("user_state_changed")
    def _user_state(ev) -> None:
        if warmer is not None and ev.new_state == "speaking":
            warmer.user_started_speaking()
        elif warmer is not None and ev.old_state == "speaking":
            warmer.user_stopped_speaking()
        if ev.new_state == "speaking":
            timer.reset()
        elif ev.old_state == "speaking" and ev.new_state == "listening":
            # the VAD reports end of speech after VAD_MIN_SILENCE of silence
            if timer.speech_end is None:
                timer.speech_end = ev.created_at - VAD_MIN_SILENCE

    @session.on("user_input_transcribed")
    def _transcribed(ev) -> None:
        if ev.is_final and warmer is not None:
            warmer.transcript_ready()
        if ev.is_final:
            timer.transcript_at = time.time()
            timer.transcript = (timer.transcript + " " + ev.transcript).strip()

    @session.on("agent_state_changed")
    def _agent_state(ev) -> None:
        if ev.new_state == "speaking" and timer.speech_end is not None:
            timer.playout_at = ev.created_at
            timer.report()
            timer.speech_end = None


server = AgentServer(
    # one warm process waits for the browser: loading and warming the models takes ~10-20 s
    num_idle_processes=1,
    initialize_process_timeout=180.0,
    job_memory_warn_mb=4000,
)


def prewarm(proc: JobProcess) -> None:
    proc.userdata["vad"] = load_vad()
    stt, kokoro = WhisperSTT(), KokoroTTS()
    t0 = time.perf_counter()
    stt.warm_up()
    kokoro.warm_up()
    logger.info("STT/TTS warm in %.1f s", time.perf_counter() - t0)
    proc.userdata["stt"], proc.userdata["kokoro"] = stt, kokoro


server.setup_fnc = prewarm


@server.rtc_session()
async def entrypoint(ctx: JobContext) -> None:
    timer = TurnTimer()
    stt, kokoro = ctx.proc.userdata["stt"], ctx.proc.userdata["kokoro"]
    session = make_session(vad=ctx.proc.userdata["vad"], stt=stt, kokoro=kokoro)
    attach_timer(session, timer, None if NO_GPU_WARMER else GpuWarmer(stt, kokoro))
    await session.start(agent=VoiceAgent(timer), room=ctx.room)
    if GREETING:
        session.say(GREETING, allow_interruptions=True, add_to_chat_ctx=False)


if __name__ == "__main__":
    cli.run_app(server)
