# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Turn detection: Silero VAD for speech/pause, Smart Turn v3 for "done?".

The same models and wiring as Pipecat's TurnAnalyzerUserTurnStopStrategy
(pipecat/bot.py uses them inside a pipeline; here they are driven directly):
every 20 ms frame goes to the VAD and to Smart Turn; when the VAD reports a
pause, Smart Turn judges the turn's audio so far; if it says "complete" the
turn ends, otherwise the user is only pausing. Smart Turn also ends a turn
after `fallback_secs` of silence on its own.

`process(frame)` returns the events that frame caused:
("speech_started", t) ("pause", t, eos) ("turn_complete", t, how) ("resumed", t)
where eos is the end of speech (pause time minus the VAD's silence window).
"""

import time
from collections import deque


class TurnDetector:
    def __init__(self, rate=16000, vad_stop_secs=0.2, vad_start_secs=0.2, fallback_secs=3.0,
                 pre_roll_secs=0.5, smart_turn=True):
        from pipecat.audio.turn.base_turn_analyzer import EndOfTurnState
        from pipecat.audio.turn.smart_turn.base_smart_turn import SmartTurnParams
        from pipecat.audio.turn.smart_turn.local_smart_turn_v3 import LocalSmartTurnAnalyzerV3
        from pipecat.audio.vad.silero import SileroVADAnalyzer
        from pipecat.audio.vad.vad_analyzer import VADParams, VADState

        self.VADState, self.EndOfTurnState = VADState, EndOfTurnState
        self.rate = rate
        self.vad = SileroVADAnalyzer(sample_rate=rate, params=VADParams(stop_secs=vad_stop_secs,
                                                                         start_secs=vad_start_secs))
        self.vad.set_sample_rate(rate)
        self.stop_secs, self.start_secs = vad_stop_secs, vad_start_secs
        self.use_smart_turn = smart_turn
        self.turn = LocalSmartTurnAnalyzerV3(sample_rate=rate, params=SmartTurnParams(stop_secs=fallback_secs))
        self.turn.set_sample_rate(rate)
        self.turn.update_vad_start_secs(vad_start_secs)
        self.speaking = False  # VAD: speech right now
        self.turn_open = False  # speech since the last completed turn
        self.last_probability = None
        frames = int(pre_roll_secs * rate / 320) + int(vad_start_secs * rate / 320) + 1
        self.pre_roll = deque(maxlen=frames)

    async def process(self, frame: bytes):
        now = time.time()
        events = []
        state = await self.vad.analyze_audio(frame)
        speaking = state == self.VADState.SPEAKING
        if speaking and not self.speaking:
            self.speaking = True
            if self.turn_open:
                events.append(("resumed", now))
            else:
                self.turn_open = True
                events.append(("speech_started", now - self.start_secs))
        elif not speaking and self.speaking and state == self.VADState.QUIET:
            self.speaking = False
            events.append(("pause", now, now - self.stop_secs))
            if self.use_smart_turn:
                result, metrics = await self.turn.analyze_end_of_turn()
                self.last_probability = getattr(metrics, "probability", None)
                if result == self.EndOfTurnState.COMPLETE:
                    events.append(("turn_complete", time.time(), "smart turn"))
                    self._end()
            else:
                events.append(("turn_complete", time.time(), "pause"))
                self._end()
        fallback = self.turn.append_audio(frame, self.speaking)
        if fallback == self.EndOfTurnState.COMPLETE and self.turn_open and not self.speaking:
            events.append(("turn_complete", time.time(), "silence fallback"))
            self._end()
        self.pre_roll.append(frame)
        return events

    def _end(self):
        self.turn_open = False
        self.turn.clear()

    def take_pre_roll(self) -> list:
        """The audio just before speech was detected, including the current frame."""
        frames = list(self.pre_roll)
        self.pre_roll.clear()
        return frames
