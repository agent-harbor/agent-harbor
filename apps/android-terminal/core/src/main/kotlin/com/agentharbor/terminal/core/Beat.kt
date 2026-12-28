// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The terminal's heartbeat to its hub (specs/Voice-Apps.md § Health, "The
// heartbeat request" and "On reconnecting"): the body every endpoint sends,
// the power samples recorded while the hub cannot be reached, and the signed
// request. The body is the endpoint protocol's (crates/ah-voice-endpoint,
// heartbeat.rs): camelCase, absent fields left out, nothing else in it.

package com.agentharbor.terminal.core

import java.io.IOException
import java.security.SecureRandom
import java.time.Instant
import java.time.temporal.ChronoUnit

/** `listening` in the heartbeat body. */
enum class BeatListening(val wire: String) { ON("on"), OFF("off"), PLAYING("playing"), SESSION("session") }

/** One charging sample recorded while the hub could not be reached. */
data class PowerSample(val at: Instant, val batteryPct: Int, val charging: ChargingState)

/** The heartbeat body. */
data class EndpointBeat(
    val uptimeSecs: Long,
    val listening: BeatListening,
    val frames: Long,
    val cannotListen: String? = null,
    val levelP50Dbfs: Double? = null,
    val levelP95Dbfs: Double? = null,
    val lastSpotterHit: Instant? = null,
    val rssiDbm: Int? = null,
    val batteryPct: Int? = null,
    val temperatureC: Double? = null,
    val charging: ChargingState? = null,
    val chargeCapped: Boolean? = null,
    val restarts: Int? = null,
    val powerLog: List<PowerSample> = emptyList(),
) {
    fun toJson(): String = buildString {
        append('{')
        append("\"uptimeSecs\":").append(uptimeSecs)
        append(",\"listening\":\"").append(listening.wire).append('"')
        cannotListen?.let { append(",\"cannotListen\":").append(MiniJson.quote(it)) }
        append(",\"frames\":").append(frames)
        levelP50Dbfs?.let { append(",\"levelP50Dbfs\":").append(number(it)) }
        levelP95Dbfs?.let { append(",\"levelP95Dbfs\":").append(number(it)) }
        lastSpotterHit?.let { append(",\"lastSpotterHit\":\"").append(RequestSigning.timestamp(it)).append('"') }
        rssiDbm?.let { append(",\"rssiDbm\":").append(it) }
        batteryPct?.let { append(",\"batteryPct\":").append(it.coerceIn(0, 100)) }
        temperatureC?.let { append(",\"temperatureC\":").append(number(it)) }
        charging?.let { append(",\"charging\":\"").append(it.wire).append('"') }
        chargeCapped?.let { append(",\"chargeCapped\":").append(it) }
        restarts?.let { append(",\"restarts\":").append(it) }
        if (powerLog.isNotEmpty()) {
            append(",\"powerLog\":[")
            powerLog.forEachIndexed { i, s ->
                if (i > 0) append(',')
                append("{\"at\":\"").append(RequestSigning.timestamp(s.at)).append('"')
                append(",\"batteryPct\":").append(s.batteryPct.coerceIn(0, 100))
                append(",\"charging\":\"").append(s.charging.wire).append("\"}")
            }
            append(']')
        }
        append('}')
    }

    private fun number(v: Double): String {
        require(v.isFinite()) { "a heartbeat number must be finite" }
        // Two decimals are more than a level or a temperature needs; Locale.ROOT keeps the dot.
        return String.format(java.util.Locale.ROOT, "%.2f", v)
    }

    companion object {
        /**
         * The body from the supervisor's report and the battery's state.
         * [refusedBy] is [ListenGate]'s reason when the terminal may not
         * listen for its hub: it is then `off`, and says why.
         */
        fun from(
            uptimeSecs: Long,
            report: ListeningReport,
            sessionHoldsMic: Boolean,
            lastSpotterHit: Instant?,
            rssiDbm: Int?,
            batteryPct: Int?,
            temperatureC: Double?,
            charging: ChargingState?,
            powerLog: List<PowerSample>,
            refusedBy: String? = null,
        ) = EndpointBeat(
            uptimeSecs = uptimeSecs,
            listening = when {
                refusedBy != null -> BeatListening.OFF
                sessionHoldsMic -> BeatListening.SESSION
                else -> BeatListening.ON
            },
            frames = report.framesSinceLast,
            // A session is not a failure: only a reason the terminal should be listening and is not.
            cannotListen = refusedBy ?: if (sessionHoldsMic) null else report.notListeningReason,
            levelP50Dbfs = if (report.framesSinceLast > 0) report.levelP50Dbfs else null,
            levelP95Dbfs = if (report.framesSinceLast > 0) report.levelP95Dbfs else null,
            lastSpotterHit = lastSpotterHit,
            rssiDbm = rssiDbm,
            batteryPct = batteryPct,
            temperatureC = temperatureC,
            charging = charging,
            chargeCapped = charging?.let { it == ChargingState.HELD_BY_CAP },
            restarts = report.restartsSinceLast,
            powerLog = powerLog,
        )
    }
}

/**
 * The charging states and battery levels recorded while the hub could not be
 * reached (§ Health, "On reconnecting"): at most one a minute, the last 24 h
 * at most (1440 samples), oldest first. In memory: a reboot loses it, which
 * the hub sees as a restarted uptime.
 */
class PowerLog(private val capacity: Int = MAX_SAMPLES, private val minGapSecs: Long = 60) {
    private val samples = ArrayDeque<PowerSample>()

    val size: Int get() = samples.size

    fun record(sample: PowerSample) {
        val last = samples.lastOrNull()
        if (last != null && ChronoUnit.SECONDS.between(last.at, sample.at) < minGapSecs) return
        if (samples.size >= capacity) samples.removeFirst()
        samples.addLast(sample)
        // Only the last 24 h count.
        while (samples.isNotEmpty() && ChronoUnit.HOURS.between(samples.first().at, sample.at) >= 24) samples.removeFirst()
    }

    fun snapshot(): List<PowerSample> = samples.toList()

    /** The hub received [sent]: forget exactly those, keeping any recorded since. */
    fun delivered(sent: List<PowerSample>) {
        val gone = sent.toSet()
        while (samples.isNotEmpty() && samples.first() in gone) samples.removeFirst()
    }

    companion object {
        const val MAX_SAMPLES = 24 * 60
    }
}

/** The outcome of one beat. */
sealed class BeatResult {
    /** The hub took it; [configVersion] changes when the endpoint's entry does. */
    data class Accepted(val configVersion: String) : BeatResult()
    data class Refused(val failure: PairingFailure, val status: Int) : BeatResult()
}

/**
 * Sends the beat, signed as the endpoint (Voice-Apps § Pairing and signed
 * requests, step 6), to `POST /api/v1/voice/endpoints/{endpointId}/heartbeat`.
 * When the hub cannot be reached, the beat's own power sample goes into the
 * [PowerLog]; the next beat that gets through carries the log once.
 */
class HeartbeatSender(
    private val hub: HubConfig,
    private val signer: DeviceSigner,
    private val endpointId: String,
    val powerLog: PowerLog = PowerLog(),
    private val http: HubHttp = UrlConnectionHttp(),
    private val clock: () -> Instant = Instant::now,
    private val random: SecureRandom = SecureRandom(),
) {
    val path: String = "/api/v1/voice/endpoints/$endpointId/heartbeat"

    /** [beat] without its power log: the log is the sender's. */
    fun send(beat: EndpointBeat): BeatResult {
        val log = powerLog.snapshot()
        val body = beat.copy(powerLog = log).toJson().toByteArray()
        val nonce = B64.encode(ByteArray(16).also { random.nextBytes(it) })
        val headers = RequestSigning.sign(signer, endpointId, "POST", path, body, clock(), nonce)
        val r = try {
            http.send("POST", hub.origin + path, headers.pairs(), body)
        } catch (e: IOException) {
            recordOwnSample(beat)
            return BeatResult.Refused(PairingFailure.UNREACHABLE, 0)
        }
        if (r.status == 200) {
            powerLog.delivered(log)
            val version = (runCatching { MiniJson.parse(r.body) }.getOrNull() as? Map<*, *>)?.get("configVersion") as? String
            return if (version != null) {
                BeatResult.Accepted(version)
            } else {
                BeatResult.Refused(PairingFailure.PROTOCOL, r.status)
            }
        }
        val failure = when (r.status) {
            401 -> PairingFailure.UNAUTHORIZED
            422 -> PairingFailure.INVALID
            404 -> PairingFailure.NOT_SERVED
            else -> PairingFailure.PROTOCOL
        }
        // A hub that answered is reachable: nothing goes into the log.
        return BeatResult.Refused(failure, r.status)
    }

    private fun recordOwnSample(beat: EndpointBeat) {
        val pct = beat.batteryPct ?: return
        val charging = beat.charging ?: return
        powerLog.record(PowerSample(clock(), pct, charging))
    }
}
