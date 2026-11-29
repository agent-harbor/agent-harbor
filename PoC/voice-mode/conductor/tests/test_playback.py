# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talker's playback when the talker streams slower than real time
(audio_io.Player; window 2's "blips in the MiniCPM audio output").

MiniCPM-o on gpu-server-002 sends its reply in whole model chunks (12
speech tokens of 40 ms, 0.48 s each) and can fall behind real time
(README.md: "1 s audio chunks with gaps, up to 7 stalls"). The player then
runs dry mid-reply. What it must do then:

- end the audio it has with a short fade, and start the next with one, so a
  stall is a pause, never a click (a waveform cut off at a non-zero sample);
- once a reply has stalled, resume it only when `rebuffer_secs` of it are
  queued or the reply is complete, so a reply that keeps falling behind
  pauses a few times for longer instead of stuttering at every chunk.

No double: the player is driven directly, as the 20 ms clock drives it.
"""

import asyncio

import numpy as np

from audio_io import OUT_RATE, Player

FADE = Player.FADE_SAMPLES


def tone(secs, amp=10000):
    return (np.full(int(OUT_RATE * secs), amp, dtype=np.int16)).tobytes()


def samples(pcm):
    return np.frombuffer(pcm, dtype=np.int16)


def take_secs(player, secs):
    return samples(player.take(int(OUT_RATE * secs) * 2))


async def test_a_stall_fades_out_and_the_resumed_audio_fades_in():
    p = Player(asyncio.get_running_loop())
    p.enqueue(tone(0.1), "r")
    out = take_secs(p, 0.2)
    n = int(OUT_RATE * 0.1)
    assert out[0] == 10000 and out[n - FADE - 1] == 10000  # untouched before the fade
    assert abs(int(out[n - 1])) < 10000 * 2 / FADE + 1  # ends at (almost) zero
    assert np.all(out[n:] == 0)
    assert not p.playing
    p.enqueue(tone(0.1), "r")  # the talker catches up
    out = take_secs(p, 0.1)
    assert abs(int(out[0])) < 10000 * 2 / FADE + 1  # starts from (almost) zero
    assert out[FADE] == 10000


async def test_a_reply_that_never_stalls_is_not_altered_inside():
    p = Player(asyncio.get_running_loop())
    p.enqueue(tone(0.1), "r")
    p.enqueue(tone(0.1), "r")
    out = take_secs(p, 0.15)
    assert out[0] == 10000 and np.all(out == 10000)  # no fade at its start, nothing dropped


async def test_a_stalled_reply_resumes_only_with_enough_queued():
    p = Player(asyncio.get_running_loop(), rebuffer_secs=0.6)
    p.enqueue(tone(0.48), "r")
    take_secs(p, 0.5)  # played, then ran dry
    p.enqueue(tone(0.48), "r")  # one chunk: less than 0.6 s queued
    assert np.all(take_secs(p, 0.1) == 0)
    assert p.playing  # the reply is still under way: held, not over
    p.enqueue(tone(0.48), "r")  # two chunks queued: it resumes
    out = take_secs(p, 0.1)
    assert out[FADE] == 10000 and p.playing


async def test_a_complete_reply_plays_what_is_left_whatever_its_length():
    p = Player(asyncio.get_running_loop(), rebuffer_secs=0.6)
    p.enqueue(tone(0.48), "r")
    take_secs(p, 0.5)
    p.enqueue(tone(0.2), "r")
    assert np.all(take_secs(p, 0.05) == 0)
    p.complete("r")
    assert take_secs(p, 0.1)[FADE] == 10000


async def test_the_next_reply_queued_behind_a_stalled_one_does_not_wait():
    p = Player(asyncio.get_running_loop(), rebuffer_secs=0.6)
    p.enqueue(tone(0.48), "r1")
    take_secs(p, 0.5)
    p.enqueue(tone(0.1), "r1")
    p.enqueue(tone(0.1, amp=5000), "r2")  # r1 cannot get more: a later reply is queued
    out = take_secs(p, 0.25)
    assert out[FADE] == 10000 and 5000 in out


async def test_the_first_chunk_plays_at_once():
    # Rebuffering applies to a reply that stalled; the first audio is never held.
    p = Player(asyncio.get_running_loop(), rebuffer_secs=0.6)
    p.enqueue(tone(0.1), "r")
    assert take_secs(p, 0.05)[0] == 10000
