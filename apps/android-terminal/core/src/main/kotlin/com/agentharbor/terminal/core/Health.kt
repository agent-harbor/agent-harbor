// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The terminal's own health (specs/Phone-PWA.md § The Terminal App, "The
// self-test"; specs/Voice-Apps.md § Health): the self-test that restarts the
// audio pipeline, re-arming the microphone after a session, saying so when it
// cannot listen, and what each heartbeat reports about listening. Plain
// Kotlin, unit-tested on the JVM; the microphone service applies the actions.
// The heartbeat's wire body is the endpoint protocol's, not defined here.

package com.agentharbor.terminal.core

/** Whether the terminal is listening, and why not when it is not. */
sealed class ListenState {
    object Listening : ListenState()

    /** A session (a dictation, a call) holds the microphone; the terminal re-arms when it ends. */
    object HandedToSession : ListenState()

    /** The recorder could not be opened [failures] times in a row; the heartbeat says so. */
    data class CannotListen(val reason: String, val failures: Int) : ListenState()
}

/** What the microphone service must do now. */
enum class ListenAction { NONE, RESTART_PIPELINE, STOP_CAPTURE, REARM }

/** What one heartbeat reports about listening (Voice-Apps § Health, "The heartbeat"). */
data class ListeningReport(
    /** Audio frames processed since the previous beat. */
    val framesSinceLast: Long,
    /** The 90th percentile of those frames' RMS levels; 0 with no frames. */
    val levelP90: Double,
    /** The median and 95th percentile of their levels in dBFS (nearest rank); null with no frames. */
    val levelP50Dbfs: Double?,
    val levelP95Dbfs: Double?,
    /** The spotter's last hit, seconds since listening started; null before the first. */
    val lastHitAt: Long?,
    val listening: Boolean,
    val notListeningReason: String?,
    /** Self-test restarts since the previous beat. */
    val restartsSinceLast: Int,
)

/**
 * Supervises the microphone. Times are seconds on the service's monotonic
 * clock. The self-test is [Watchdog]'s; this adds the session hand-over, the
 * re-arm after it, and a terminal that keeps retrying but reports that it
 * cannot listen instead of going quiet (§ Health, "Recovery"). It is shared by
 * the capture thread and the link's thread, so every call is synchronized.
 */
class ListenerSupervisor(
    limits: WatchdogLimits = WatchdogLimits.forTerminal(),
    /** Consecutive recorder failures after which the heartbeat reports "cannot listen". */
    private val failuresBeforeReport: Int = 3,
    /** How long to wait before retrying a recorder that failed. */
    private val retrySeconds: Long = 10,
) {
    private val watchdog = Watchdog(limits)
    // One beat's levels: at 50 frames a second, 30 s; older ones drop if no beat is taken.
    private val levels = ArrayDeque<Double>()
    private var frames = 0L
    private var restarts = 0
    private var failures = 0
    private var lastFailureAt = 0L
    private var lastFailureReason = ""
    private var lastHit: Long? = null

    @Volatile
    var state: ListenState = ListenState.Listening
        private set

    /** The pipeline (re)started and its recorder is open. */
    @Synchronized
    fun onPipelineStarted(now: Long) {
        failures = 0
        state = ListenState.Listening
        watchdog.onPipelineRestarted(now)
    }

    @Synchronized
    fun onFrame(now: Long, rms: Double) {
        if (state != ListenState.Listening) return
        frames++
        if (levels.size >= MAX_LEVELS) levels.removeFirst()
        levels.addLast(rms)
        watchdog.onFrames(now, rms)
    }

    @Synchronized
    fun onSpotterHit(at: Long) {
        lastHit = at
    }

    /** The recorder could not be opened or stopped delivering with an error. */
    @Synchronized
    fun onRecorderFailed(now: Long, reason: String) {
        failures++
        lastFailureAt = now
        lastFailureReason = reason
        if (failures >= failuresBeforeReport) state = ListenState.CannotListen(reason, failures)
    }

    /** A session takes the microphone: capture stops, and nothing restarts it meanwhile. */
    @Synchronized
    fun onSessionStarted(): ListenAction {
        state = ListenState.HandedToSession
        return ListenAction.STOP_CAPTURE
    }

    /** The session ended: re-arm the microphone, every time. */
    @Synchronized
    fun onSessionEnded(): ListenAction {
        if (state != ListenState.HandedToSession) return ListenAction.NONE
        state = ListenState.Listening
        return ListenAction.REARM
    }

    /** Called about once a second: whether the pipeline must restart. */
    @Synchronized
    fun tick(now: Long): ListenAction {
        return when (val s = state) {
            ListenState.HandedToSession -> ListenAction.NONE
            is ListenState.CannotListen, ListenState.Listening -> when {
                failures > 0 -> if (now - lastFailureAt >= retrySeconds) retry(now) else ListenAction.NONE
                s == ListenState.Listening && watchdog.check(now) == Verdict.RESTART_PIPELINE -> {
                    restarts++
                    watchdog.onPipelineRestarted(now)
                    ListenAction.RESTART_PIPELINE
                }
                else -> ListenAction.NONE
            }
        }
    }

    private fun retry(now: Long): ListenAction {
        lastFailureAt = now
        restarts++
        return ListenAction.RESTART_PIPELINE
    }

    /** The listening part of the next heartbeat; starts a new beat window. */
    @Synchronized
    fun report(): ListeningReport {
        val sorted = levels.sorted()
        val p90 = if (sorted.isEmpty()) 0.0 else sorted[((sorted.size - 1) * 9) / 10]
        // Nearest rank, as the hub reads them: the value at ceil(n * p / 100).
        fun rankDbfs(pct: Int): Double? =
            if (sorted.isEmpty()) null else dbfs(sorted[maxOf(0, (sorted.size * pct + 99) / 100 - 1)])
        val s = state
        val r = ListeningReport(
            framesSinceLast = frames,
            levelP90 = p90,
            levelP50Dbfs = rankDbfs(50),
            levelP95Dbfs = rankDbfs(95),
            lastHitAt = lastHit,
            listening = s == ListenState.Listening && failures == 0,
            notListeningReason = when {
                s is ListenState.CannotListen -> s.reason
                s == ListenState.HandedToSession -> "handed to a session"
                failures > 0 -> lastFailureReason
                else -> null
            },
            restartsSinceLast = restarts,
        )
        frames = 0
        restarts = 0
        levels.clear()
        return r
    }

    companion object {
        const val MAX_LEVELS = 1500

        /** The floor a level in dBFS is clamped to: digital silence has no finite level. */
        const val SILENCE_DBFS = -120.0

        /** An RMS level (full scale = 1.0) in dBFS, no lower than [SILENCE_DBFS]. */
        fun dbfs(rms: Double): Double = if (rms <= 0.0) SILENCE_DBFS else maxOf(SILENCE_DBFS, 20 * kotlin.math.log10(rms))
    }
}
