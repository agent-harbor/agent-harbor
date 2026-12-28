// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

// Tests of the terminal's self-test, re-arming and listening report
// (specs/Phone-PWA.md § The Terminal App, "The self-test"; specs/Voice-Apps.md
// § Health; plan PHN-T2, phn_t2_watchdog_tests, the terminal's half).
//
// Fixture input: 20 ms frames of generated PCM (digital silence, or seeded
// room noise), at 50 frames a second, with the level each frame's RMS as the
// microphone service computes it. Nothing is mocked: the supervisor is plain
// Kotlin and is driven by the fixture's own clock. The hub's half (dead after
// 3 missed beats, deaf after 5 minutes, not charging, hot) is the hub's code.

import java.util.Random
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

private const val FRAMES_PER_SECOND = 50

/** Feeds [seconds] of fixture frames from [from], ticking once a second; returns the seconds at which it asked to restart. */
private fun run(
    s: ListenerSupervisor,
    from: Long,
    seconds: Long,
    frame: (Int) -> ShortArray?,
): List<Long> {
    val restarts = mutableListOf<Long>()
    var i = 0
    for (t in from until from + seconds) {
        repeat(FRAMES_PER_SECOND) {
            frame(i++)?.let { s.onFrame(t, EnergyVad.rms(it)) }
        }
        if (s.tick(t + 1) == ListenAction.RESTART_PIPELINE) {
            restarts += t + 1
            s.onPipelineStarted(t + 1)
        }
    }
    return restarts
}

private val silence = ShortArray(320)

private fun roomNoise(seed: Long = 3): (Int) -> ShortArray {
    val rnd = Random(seed)
    return { ShortArray(320) { (rnd.nextGaussian() * 0.001 * 32767).toInt().toShort() } }
}

class ListenerSupervisorTest {
    @Test
    fun `a silenced input restarts the pipeline after 3 minutes, not before`() {
        val s = ListenerSupervisor()
        s.onPipelineStarted(0)
        val restarts = run(s, 0, 400) { silence }
        assertTrue(restarts.isNotEmpty())
        // No sound since the start at 0 s: more than 180 s of it restarts at 181 s.
        assertEquals(181L, restarts[0])
        // Still silent after the restart: the self-test keeps trying, every 3 minutes.
        assertTrue(restarts.size == 2 && restarts[1] - restarts[0] in 180..182, "$restarts")
    }

    @Test
    fun `frames that stop restart the pipeline after 30 s`() {
        val s = ListenerSupervisor()
        s.onPipelineStarted(0)
        val noise = roomNoise()
        val restarts = run(s, 0, 80) { i -> if (i < 10 * FRAMES_PER_SECOND) noise(i) else null }
        assertTrue(restarts.isNotEmpty())
        // The last frame is at 9 s; more than 30 s without one restarts at 40 s.
        assertEquals(40L, restarts[0])
    }

    @Test
    fun `a quiet room is not restarted`() {
        val s = ListenerSupervisor()
        s.onPipelineStarted(0)
        assertEquals(emptyList(), run(s, 0, 600, roomNoise()))
    }

    @Test
    fun `the microphone is re-armed after every session`() {
        val s = ListenerSupervisor()
        s.onPipelineStarted(0)
        var t = 0L
        repeat(3) {
            assertEquals(ListenAction.STOP_CAPTURE, s.onSessionStarted())
            // A session may be long, and no frames reach the terminal: no restart meanwhile.
            assertEquals(emptyList(), run(s, t, 300) { null })
            t += 300
            val report = s.report()
            assertTrue(!report.listening)
            assertEquals("handed to a session", report.notListeningReason)
            assertEquals(ListenAction.REARM, s.onSessionEnded())
            s.onPipelineStarted(t)
            assertEquals(ListenState.Listening, s.state)
            assertEquals(emptyList(), run(s, t, 60, roomNoise()))
            t += 60
        }
        assertEquals(ListenAction.NONE, s.onSessionEnded(), "re-arming only follows a session")
    }

    @Test
    fun `a terminal that cannot listen says so and keeps retrying`() {
        val s = ListenerSupervisor()
        s.onPipelineStarted(0)
        s.onRecorderFailed(1, "the recorder could not be opened")
        assertIs<ListenState.Listening>(s.state)
        val first = s.report()
        assertTrue(!first.listening)
        assertEquals("the recorder could not be opened", first.notListeningReason)
        assertEquals(ListenAction.NONE, s.tick(5))
        assertEquals(ListenAction.RESTART_PIPELINE, s.tick(11))
        s.onRecorderFailed(11, "the recorder could not be opened")
        s.onRecorderFailed(21, "the recorder could not be opened")
        val cannot = assertIs<ListenState.CannotListen>(s.state)
        assertEquals(3, cannot.failures)
        assertEquals(ListenAction.RESTART_PIPELINE, s.tick(31))
        assertTrue(!s.report().listening)
        s.onPipelineStarted(32)
        assertEquals(ListenState.Listening, s.state)
        val back = s.report()
        assertTrue(back.listening)
        assertNull(back.notListeningReason)
    }

    @Test
    fun `each beat reports its own frames, level and restarts`() {
        val s = ListenerSupervisor()
        s.onPipelineStarted(0)
        run(s, 0, 30, roomNoise())
        s.onSpotterHit(12)
        val a = s.report()
        assertEquals(30L * FRAMES_PER_SECOND, a.framesSinceLast)
        assertTrue(a.levelP90 in 0.0009..0.0013, "p90 ${a.levelP90}")
        assertEquals(12L, a.lastHitAt)
        assertEquals(0, a.restartsSinceLast)
        val b = s.report()
        assertEquals(0L, b.framesSinceLast)
        assertEquals(0.0, b.levelP90)
        assertEquals(12L, b.lastHitAt, "the last hit is kept until a newer one")
        run(s, 30, 400) { silence }
        assertTrue(s.report().restartsSinceLast >= 1)
    }
}
