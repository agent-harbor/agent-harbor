// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The endpoint's half of the trigger pipeline (specs/Voice-Apps.md § The
// Trigger Pipeline, § The rolling buffer): microphone frames go through the
// VAD into a 30 s rolling buffer in memory, the keyword spotter listens, and
// only on a hit is an excerpt cut from the buffer. Plain Kotlin, unit-tested
// on the JVM; the Android microphone service feeds it frames.
//
// Audio is 16 kHz mono 16-bit PCM. Times are sample positions counted from
// the start of listening (a `Long`, so weeks of listening never wrap).

package com.agentharbor.terminal.core

import kotlin.math.max
import kotlin.math.min
import kotlin.math.sqrt

const val SAMPLE_RATE = 16_000

fun seconds(s: Double): Long = (s * SAMPLE_RATE).toLong()

/**
 * The most recent [capacity] samples of microphone audio, in memory only
 * (Voice-Apps § The rolling buffer). Nothing here writes to disk or
 * serialises the audio. Locking the pages and keeping them out of crash dumps
 * is the platform's part, where it allows it: the JVM and Android give a
 * Kotlin array neither, so the buffer is kept small, overwritten continuously
 * and zeroed when listening stops.
 */
class RollingBuffer(val capacity: Int = SAMPLE_RATE * 30) {
    private val ring = ShortArray(capacity)

    /** Samples written since listening started (the position after the newest sample). */
    var end: Long = 0
        private set

    /** The oldest position still held. */
    val start: Long get() = max(0L, end - capacity)

    fun write(frame: ShortArray) {
        for (s in frame) {
            ring[(end % capacity).toInt()] = s
            end++
        }
    }

    /** The samples in [from, to), clamped to what is held; null when nothing of it is. */
    fun slice(from: Long, to: Long): ShortArray? {
        val a = max(from, start)
        val b = min(to, end)
        if (a >= b) return null
        return ShortArray((b - a).toInt()) { ring[((a + it) % capacity).toInt()] }
    }

    /** Listening is switched off: the audio is overwritten with zeros and forgotten. */
    fun clear() {
        ring.fill(0)
        end = 0
    }

    internal fun allZero(): Boolean = ring.all { it.toInt() == 0 }
}

/** A speech segment's start or end, as the VAD decides it. */
sealed class VadEvent {
    data class SegmentStart(val at: Long) : VadEvent()
    data class SegmentEnd(val at: Long) : VadEvent()
}

interface Vad {
    /** One frame, whose first sample is at [at]. Returns the segment boundary it decides, if any. */
    fun process(frame: ShortArray, at: Long): VadEvent?

    fun reset()
}

/** The tuning of [EnergyVad]; the defaults suit a phone microphone in a room. */
data class EnergyVadConfig(
    /** A frame is speech when its RMS is this many times the noise floor (4 = 12 dB). */
    val ratio: Double = 4.0,
    /** And above this RMS (full scale = 1.0), so a silent room's floor does not make hiss speech. */
    val minRms: Double = 0.003,
    /** Consecutive speech frames that open a segment (60 ms at 20 ms frames). */
    val onsetFrames: Int = 3,
    /** Audio kept before the first speech frame, so a word's start is not cut. */
    val preRollSamples: Long = seconds(0.2),
    /** Consecutive non-speech frames that close a segment. */
    val hangoverFrames: Int = 25,
    /** How fast the floor rises while frames are louder than it, per frame: 0.3 %, about 9 s per 12 dB. */
    val riseFactor: Double = 1.003,
)

/**
 * An energy VAD with an adaptive noise floor: plain arithmetic, cheap enough
 * for an old phone beside the spotter. The floor follows quiet frames at once
 * and rises slowly under loud ones, so a fan or a fridge that starts is
 * learned as noise instead of holding a segment open.
 */
class EnergyVad(private val config: EnergyVadConfig = EnergyVadConfig()) : Vad {
    private var floor = -1.0
    private var speechRun = 0
    private var silenceRun = 0
    private var firstSpeechAt = 0L
    private var open = false

    override fun reset() {
        floor = -1.0
        speechRun = 0
        silenceRun = 0
        open = false
    }

    override fun process(frame: ShortArray, at: Long): VadEvent? {
        val level = rms(frame)
        if (floor < 0) floor = max(level, 1e-6)
        val speech = level > floor * config.ratio && level > config.minRms
        floor = if (level < floor) level.coerceAtLeast(1e-6) else floor * config.riseFactor
        if (speech) {
            if (speechRun == 0) firstSpeechAt = at
            speechRun++
            silenceRun = 0
            if (!open && speechRun >= config.onsetFrames) {
                open = true
                return VadEvent.SegmentStart(max(0L, firstSpeechAt - config.preRollSamples))
            }
        } else {
            speechRun = 0
            if (open && ++silenceRun >= config.hangoverFrames) {
                open = false
                silenceRun = 0
                return VadEvent.SegmentEnd(at + frame.size)
            }
        }
        return null
    }

    companion object {
        fun rms(frame: ShortArray): Double {
            if (frame.isEmpty()) return 0.0
            var sum = 0.0
            for (s in frame) {
                val v = s / 32768.0
                sum += v * v
            }
            return sqrt(sum / frame.size)
        }
    }
}

/** A spotter hit (Voice-Apps § The Trigger Pipeline: word, time, score). */
data class SpotterHit(val word: String, val at: Long, val score: Double)

/**
 * The keyword spotter, listening for every reachable trigger word. Which
 * spotter the endpoint runs is VA-P1's decision; until then only
 * [StubSpotter] implements this.
 */
interface Spotter {
    val words: Set<String>

    /** One frame, whose first sample is at [at]. Returns the hits it decided on this frame. */
    fun process(frame: ShortArray, at: Long): List<SpotterHit>

    fun reset()
}

/**
 * STUB, not a keyword spotter: it never listens to the audio and reports
 * exactly the hits it is given, when their time comes. It stands behind the
 * [Spotter] interface until VA-P1 picks the endpoint's spotter, and serves the
 * tests meanwhile.
 */
class StubSpotter(scripted: List<SpotterHit> = emptyList()) : Spotter {
    private val pending = scripted.sortedBy { it.at }.toMutableList()

    override val words: Set<String> = scripted.map { it.word }.toSet()

    override fun process(frame: ShortArray, at: Long): List<SpotterHit> {
        val frameEnd = at + frame.size
        val due = pending.takeWhile { it.at < frameEnd }
        repeat(due.size) { pending.removeAt(0) }
        return due
    }

    override fun reset() = pending.clear()

    companion object {
        /** Marks this as a stub wherever it is reported. */
        const val IS_STUB = true
    }
}

/** How the excerpt is cut (Voice-Apps § The rolling buffer). */
data class ExcerptLimits(
    /** At most this much before the hit (the app's `context_before`; default 10 s, at most 30 s). */
    val contextBefore: Long = seconds(10.0),
    /** The excerpt ends at the utterance's VAD end, at most this much after the hit. */
    val afterHit: Long = seconds(8.0),
) {
    init {
        require(contextBefore in 1..seconds(30.0)) { "context_before is 1 sample to 30 s" }
        require(afterHit in 1..seconds(8.0)) { "the excerpt ends at most 8 s after the hit" }
    }
}

/**
 * The only audio that leaves the endpoint: from the trigger's segment start
 * (at most [ExcerptLimits.contextBefore] before the first hit) to the
 * segment's end (at most [ExcerptLimits.afterHit] after it). [hits] are every
 * hit inside it, in the order of their times; the hub arbitrates them.
 */
class Excerpt(val hits: List<SpotterHit>, val start: Long, val end: Long, val pcm: ShortArray)

/**
 * Frames in, excerpts out. One excerpt per speech segment with a hit; a hit
 * outside a segment is dropped, and so is everything without a hit. A segment
 * still open [ExcerptLimits.afterHit] after its first hit is cut there, and
 * the speech after the cut is a new segment.
 */
class TriggerPipeline(
    private val vad: Vad,
    private val spotter: Spotter,
    private val limits: ExcerptLimits = ExcerptLimits(),
    val buffer: RollingBuffer = RollingBuffer(),
) {
    private var segmentStart: Long? = null
    private val hits = mutableListOf<SpotterHit>()

    /** Hits the pipeline dropped because no segment was open: a count, no audio. */
    var droppedHits = 0
        private set

    /** One microphone frame. Returns the excerpt it completes, if any. */
    fun onFrame(frame: ShortArray): Excerpt? {
        val at = buffer.end
        buffer.write(frame)
        val frameEnd = buffer.end
        val event = vad.process(frame, at)
        if (event is VadEvent.SegmentStart) segmentStart = event.at
        for (h in spotter.process(frame, at)) {
            if (segmentStart != null) hits += h else droppedHits++
        }
        val first = hits.firstOrNull()
        return when {
            event is VadEvent.SegmentEnd -> {
                val out = first?.let { cut(min(event.at, it.at + limits.afterHit)) }
                segmentStart = null
                hits.clear()
                out
            }
            first != null && frameEnd >= first.at + limits.afterHit -> {
                val cutAt = first.at + limits.afterHit
                val out = cut(cutAt)
                segmentStart = cutAt
                // Hits at or after the cut belong to the new segment.
                val rest = hits.filter { it.at >= cutAt }
                hits.clear()
                hits += rest
                out
            }
            else -> null
        }
    }

    private fun cut(end: Long): Excerpt? {
        val first = hits.first()
        // The start is the segment's, no earlier than context_before before the
        // hit, and no earlier than the oldest audio the buffer still holds.
        val start = maxOf(segmentStart ?: first.at, first.at - limits.contextBefore, buffer.start)
        val pcm = buffer.slice(start, end) ?: return null
        return Excerpt(hits.filter { it.at < end }.toList(), start, start + pcm.size, pcm)
    }

    /** Listening is switched off: the buffer is cleared and nothing pending is kept. */
    fun stop() {
        buffer.clear()
        vad.reset()
        spotter.reset()
        segmentStart = null
        hits.clear()
    }
}
