// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

// Tests of the VAD, the rolling buffer and the excerpt (specs/Voice-Apps.md
// § The Trigger Pipeline, § The rolling buffer; plan PHN-T1).
//
// Fixture PCM: generated here, deterministically (seeded noise, tones, and
// "syllables" of 200 ms tone and 100 ms gap), so each segment boundary is
// known to the frame. No microphone and no audio file is involved.
//
// The spotter is StubSpotter, which reports scripted hits: the endpoint's
// spotter waits on VA-P1's pick. These tests therefore check where the
// pipeline cuts the excerpt for a hit, not whether a word is recognised.

import java.util.Random
import kotlin.math.PI
import kotlin.math.sin
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlin.test.assertTrue

private const val FRAME = 320

/** Builds fixture PCM, 16 kHz mono. */
private class Pcm(seed: Long = 1) {
    private val rnd = Random(seed)
    private val out = ArrayList<Short>()

    private fun clip(v: Double): Short = (v.coerceIn(-1.0, 1.0) * 32767).toInt().toShort()

    fun noise(sec: Double, sd: Double = 0.001) = apply {
        repeat(seconds(sec).toInt()) { out += clip(rnd.nextGaussian() * sd) }
    }

    fun tone(sec: Double, amp: Double = 0.1, hz: Double = 300.0, noiseSd: Double = 0.001) = apply {
        val n0 = out.size
        repeat(seconds(sec).toInt()) {
            val t = (n0 + it).toDouble() / SAMPLE_RATE
            out += clip(amp * sin(2 * PI * hz * t) + rnd.nextGaussian() * noiseSd)
        }
    }

    /** Speech-like: 200 ms voiced, 100 ms gap, for [sec] seconds (a whole number of 0.3 s cycles). */
    fun syllables(sec: Double) = apply {
        val cycles = Math.round(sec / 0.3).toInt()
        repeat(cycles) { tone(0.2).noise(0.1) }
    }

    fun build(): ShortArray = ShortArray(out.size) { out[it] }
}

private fun frames(pcm: ShortArray): List<ShortArray> = (0 until pcm.size / FRAME).map { pcm.copyOfRange(it * FRAME, (it + 1) * FRAME) }

private fun vadEvents(pcm: ShortArray, vad: Vad = EnergyVad()): List<VadEvent> {
    val events = mutableListOf<VadEvent>()
    var at = 0L
    for (f in frames(pcm)) {
        vad.process(f, at)?.let { events += it }
        at += f.size
    }
    return events
}

private fun excerpts(pipeline: TriggerPipeline, pcm: ShortArray): List<Excerpt> = frames(pcm).mapNotNull { pipeline.onFrame(it) }

private fun hit(at: Double, word: String = "vega") = SpotterHit(word, seconds(at), 0.9)

class RollingBufferTest {
    @Test
    fun `it holds exactly the last 30 s`() {
        val b = RollingBuffer()
        assertEquals(480_000, b.capacity)
        val total = seconds(31.0)
        var i = 0L
        while (i < total) {
            b.write(ShortArray(FRAME) { ((i + it) % 30_011).toInt().toShort() })
            i += FRAME
        }
        assertEquals(total, b.end)
        assertEquals(total - 480_000, b.start)
        assertNull(b.slice(0, seconds(1.0)), "audio older than 30 s is gone")
        val s = b.slice(b.start, b.start + 3)!!
        assertContentEquals(ShortArray(3) { ((b.start + it) % 30_011).toInt().toShort() }, s)
        assertEquals(480_000, b.slice(0, Long.MAX_VALUE)!!.size, "a slice is clamped to what is held")
    }

    @Test
    fun `switching listening off zeroes and forgets the audio`() {
        val b = RollingBuffer()
        b.write(Pcm().tone(2.0).build())
        assertTrue(!b.allZero())
        b.clear()
        assertTrue(b.allZero())
        assertEquals(0, b.end)
        assertNull(b.slice(0, seconds(2.0)))
    }
}

class EnergyVadTest {
    @Test
    fun `a quiet room has no segment`() {
        assertEquals(emptyList(), vadEvents(Pcm().noise(20.0).build()))
    }

    @Test
    fun `a steady hum from the start is noise`() {
        assertEquals(emptyList(), vadEvents(Pcm().tone(20.0, amp = 0.05, hz = 120.0).build()))
    }

    @Test
    fun `a burst of sound is one segment with its pre-roll and hangover`() {
        val pcm = Pcm().noise(5.0).tone(1.2).noise(3.0).build()
        // Speech starts at 5.0 s: the start is 200 ms earlier. It stops at
        // 6.2 s: the segment ends after 25 quiet frames (500 ms).
        assertEquals(listOf(VadEvent.SegmentStart(seconds(4.8)), VadEvent.SegmentEnd(seconds(6.7))), vadEvents(pcm))
    }

    @Test
    fun `a click shorter than the onset is not speech`() {
        assertEquals(emptyList(), vadEvents(Pcm().noise(2.0).tone(0.04).noise(2.0).build()))
        assertEquals(1, vadEvents(Pcm().noise(2.0).tone(0.06).noise(2.0).build()).filterIsInstance<VadEvent.SegmentStart>().size)
    }

    @Test
    fun `gaps between syllables keep one segment`() {
        val events = vadEvents(Pcm().noise(1.0).syllables(6.0).noise(2.0).build())
        assertEquals(listOf(VadEvent.SegmentStart(seconds(0.8)), VadEvent.SegmentEnd(seconds(7.4))), events)
    }

    @Test
    fun `a noise that starts and stays is learned and closes its segment`() {
        val events = vadEvents(Pcm().noise(5.0).tone(30.0, amp = 0.02, hz = 120.0).build())
        assertEquals(2, events.size, "$events")
        assertEquals(VadEvent.SegmentStart(seconds(4.8)), events[0])
        val end = (events[1] as VadEvent.SegmentEnd).at
        assertTrue(end < seconds(20.0), "the hum is noise within 15 s, ended at ${end / SAMPLE_RATE.toDouble()} s")
    }
}

class TriggerPipelineTest {
    @Test
    fun `the spotter is a labelled stub that reports only its script`() {
        assertTrue(StubSpotter.IS_STUB)
        val s = StubSpotter(listOf(hit(1.0)))
        assertEquals(emptyList(), s.process(ShortArray(FRAME), seconds(0.5)))
        assertEquals(listOf(hit(1.0)), s.process(ShortArray(FRAME), seconds(1.0)))
        assertEquals(emptyList(), s.process(ShortArray(FRAME), seconds(1.0)))
    }

    @Test
    fun `a hit cuts the excerpt from its segment start to its end`() {
        val pcm = Pcm().noise(3.0).syllables(2.1).noise(3.0).build()
        val p = TriggerPipeline(EnergyVad(), StubSpotter(listOf(hit(4.5))))
        val out = excerpts(p, pcm)
        assertEquals(1, out.size)
        val e = out[0]
        assertEquals(seconds(2.8), e.start)
        assertEquals(seconds(5.5), e.end)
        assertEquals(listOf(hit(4.5)), e.hits)
        assertContentEquals(pcm.copyOfRange(e.start.toInt(), e.end.toInt()), e.pcm)
    }

    @Test
    fun `no hit, no excerpt, and a hit outside speech is dropped`() {
        val pcm = Pcm().noise(2.0).syllables(3.0).noise(4.0).build()
        assertEquals(emptyList(), excerpts(TriggerPipeline(EnergyVad(), StubSpotter()), pcm))
        val p = TriggerPipeline(EnergyVad(), StubSpotter(listOf(hit(7.5))))
        assertEquals(emptyList(), excerpts(p, pcm))
        assertEquals(1, p.droppedHits)
    }

    @Test
    fun `the excerpt starts at most context_before before the hit`() {
        val pcm = Pcm().noise(1.0).syllables(15.0).noise(2.0).build()
        val e = excerpts(TriggerPipeline(EnergyVad(), StubSpotter(listOf(hit(14.0)))), pcm).single()
        assertEquals(seconds(4.0), e.start)
        assertEquals(seconds(16.4), e.end)
    }

    @Test
    fun `the excerpt ends at most 8 s after the hit, and the speech after is a new segment`() {
        val pcm = Pcm().noise(1.0).syllables(18.9).noise(2.0).build()
        val p = TriggerPipeline(EnergyVad(), StubSpotter(listOf(hit(3.0), hit(15.0, "classroom"))))
        val out = excerpts(p, pcm)
        assertEquals(2, out.size)
        assertEquals(seconds(0.8), out[0].start)
        assertEquals(seconds(11.0), out[0].end)
        assertEquals(listOf(hit(3.0)), out[0].hits)
        assertEquals(seconds(11.0), out[1].start)
        assertEquals(seconds(20.3), out[1].end)
        assertEquals(listOf(hit(15.0, "classroom")), out[1].hits)
    }

    @Test
    fun `hits of one segment travel together, in time order`() {
        val pcm = Pcm().noise(1.0).syllables(3.0).noise(2.0).build()
        val e = excerpts(TriggerPipeline(EnergyVad(), StubSpotter(listOf(hit(2.5, "classroom"), hit(1.5)))), pcm).single()
        assertEquals(listOf(hit(1.5), hit(2.5, "classroom")), e.hits)
    }

    @Test
    fun `the excerpt never reaches past the 30 s the buffer holds`() {
        // An app's context_before of 30 s plus the speech after the hit is
        // longer than the buffer: the excerpt starts at its oldest sample.
        val pcm = Pcm().noise(0.5).syllables(35.1).noise(2.0).build()
        val p = TriggerPipeline(EnergyVad(), StubSpotter(listOf(hit(34.0))), ExcerptLimits(contextBefore = seconds(30.0)))
        val e = excerpts(p, pcm).single()
        assertEquals(e.end - seconds(30.0), e.start)
        assertEquals(480_000, e.pcm.size)
        assertContentEquals(pcm.copyOfRange(e.start.toInt(), e.end.toInt()), e.pcm)
    }

    @Test
    fun `switching listening off clears the buffer and the pending hit`() {
        val speech = Pcm().noise(1.0).syllables(3.0).build()
        val p = TriggerPipeline(EnergyVad(), StubSpotter(listOf(hit(3.0))))
        assertEquals(emptyList(), excerpts(p, speech))
        p.stop()
        assertTrue(p.buffer.allZero())
        assertEquals(0, p.buffer.end)
        assertEquals(emptyList(), excerpts(p, Pcm(2).noise(3.0).build()))
    }

    @Test
    fun `the limits are the spec's`() {
        assertEquals(seconds(10.0), ExcerptLimits().contextBefore)
        assertEquals(seconds(8.0), ExcerptLimits().afterHit)
        assertFailsWith<IllegalArgumentException> { ExcerptLimits(contextBefore = seconds(31.0)) }
        assertFailsWith<IllegalArgumentException> { ExcerptLimits(afterHit = seconds(9.0)) }
    }
}
