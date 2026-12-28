// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

// Tests of the heartbeat body, the offline power log and the signed beat
// (specs/Voice-Apps.md § Health, "The heartbeat request", "On reconnecting";
// plan PHN-T2).
//
// The sender talks real HTTP over loopback to a FIXTURE HUB in this file, as
// PairingTest does, and for the same reason: the hub is the Rust
// ah-rest-server, a heavy build a JVM unit run must not need. The fixture
// checks what the hub checks: the signature (with the JCA's Ed25519, signer
// equal to the path's endpoint id) and a body with only the protocol's field
// names (crates/ah-voice-endpoint, heartbeat.rs: unknown fields are refused).

import com.sun.net.httpserver.HttpServer
import java.net.InetAddress
import java.net.InetSocketAddress
import java.nio.ByteBuffer
import java.security.KeyFactory
import java.security.MessageDigest
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import java.time.Instant
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

private val BEAT_FIELDS = setOf(
    "uptimeSecs", "listening", "cannotListen", "frames", "levelP50Dbfs", "levelP95Dbfs", "lastSpotterHit",
    "rssiDbm", "batteryPct", "temperatureC", "charging", "chargeCapped", "restarts", "powerLog", "notes",
)

/** A hub's heartbeat route for one paired endpoint. */
private class BeatHub(private val endpointId: String, private val publicKey: ByteArray) : AutoCloseable {
    private val server = HttpServer.create(InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0)
    val beats = mutableListOf<Map<*, *>>()
    var paired = true

    val origin: String get() = "http://127.0.0.1:${server.address.port}"

    init {
        server.createContext("/") { ex ->
            synchronized(this) {
                val body = ex.requestBody.readBytes()
                val path = ex.requestURI.rawPath
                val h = { n: String -> ex.requestHeaders.getFirst(n) }
                val (status, answer) = when {
                    ex.requestMethod != "POST" || path != "/api/v1/voice/endpoints/$endpointId/heartbeat" -> 404 to "{}"
                    !paired || h("X-AH-Endpoint") != endpointId -> 401 to "{\"error\":\"the key is not paired\"}"
                    !verify(ex.requestMethod, path, h("X-AH-Timestamp"), h("X-AH-Nonce"), h("X-AH-Signature"), body) ->
                        401 to "{\"error\":\"bad signature\"}"
                    else -> {
                        val o = runCatching { MiniJson.parse(body.toString(Charsets.UTF_8)) as Map<*, *> }.getOrNull()
                        if (o == null || !BEAT_FIELDS.containsAll(o.keys)) {
                            422 to "{\"error\":\"unknown field\"}"
                        } else {
                            beats += o
                            200 to "{\"configVersion\":\"v7\"}"
                        }
                    }
                }
                val bytes = answer.toByteArray()
                ex.sendResponseHeaders(status, bytes.size.toLong())
                ex.responseBody.use { it.write(bytes) }
            }
        }
        server.start()
    }

    override fun close() = server.stop(0)

    private fun lp(fields: List<ByteArray>): ByteArray {
        val b = ByteBuffer.allocate(fields.sumOf { 8 + it.size })
        fields.forEach { b.putLong(it.size.toLong()).put(it) }
        return b.array()
    }

    private fun verify(method: String, path: String, ts: String?, nonce: String?, sig: String?, body: ByteArray): Boolean {
        val s = sig?.let { B64.decode(it, 64) } ?: return false
        ts ?: return false
        nonce ?: return false
        val ctx = lp(
            listOf(
                endpointId.toByteArray(), method.toByteArray(), path.toByteArray(), ts.toByteArray(), nonce.toByteArray(),
                MessageDigest.getInstance("SHA-256").digest(body),
            ),
        )
        val msg = "AH/context/v1".toByteArray() + lp(listOf("AH/voice-endpoint/request/v1".toByteArray(), ctx))
        val pub = KeyFactory.getInstance("Ed25519")
            .generatePublic(X509EncodedKeySpec(byteArrayOf(0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00) + publicKey))
        return Signature.getInstance("Ed25519").run {
            initVerify(pub)
            update(msg)
            verify(s)
        }
    }
}

private fun report(frames: Long = 1500, reason: String? = null) = ListeningReport(
    framesSinceLast = frames, levelP90 = 0.01, levelP50Dbfs = if (frames > 0) -52.5 else null,
    levelP95Dbfs = if (frames > 0) -31.25 else null, lastHitAt = null, listening = reason == null,
    notListeningReason = reason, restartsSinceLast = 1,
)

private val T0: Instant = Instant.parse("2026-12-24T12:00:00Z")

class EndpointBeatTest {
    @Test
    fun `a minimal beat has only the required fields`() {
        val o = MiniJson.parse(EndpointBeat(42, BeatListening.PLAYING, 0).toJson())
        assertEquals(mapOf("uptimeSecs" to 42.0, "listening" to "playing", "frames" to 0.0), o)
    }

    @Test
    fun `a full beat uses the protocol's names and values`() {
        val beat = EndpointBeat.from(
            uptimeSecs = 600, report = report(), sessionHoldsMic = false, lastSpotterHit = T0, rssiDbm = -61,
            batteryPct = 80, temperatureC = 34.5, charging = ChargingState.HELD_BY_CAP,
            powerLog = listOf(PowerSample(T0, 79, ChargingState.ON_BATTERY)),
        )
        val o = MiniJson.parse(beat.toJson()) as Map<*, *>
        assertTrue(BEAT_FIELDS.containsAll(o.keys), "${o.keys}")
        assertEquals("on", o["listening"])
        assertEquals(1500.0, o["frames"])
        assertEquals(-52.5, o["levelP50Dbfs"])
        assertEquals(-31.25, o["levelP95Dbfs"])
        assertEquals("2026-12-24T12:00:00.000Z", o["lastSpotterHit"])
        assertEquals("held_by_cap", o["charging"])
        assertEquals(true, o["chargeCapped"])
        assertEquals(1.0, o["restarts"])
        assertEquals(listOf(mapOf("at" to "2026-12-24T12:00:00.000Z", "batteryPct" to 79.0, "charging" to "on_battery")), o["powerLog"])
        assertNull(o["cannotListen"])
    }

    @Test
    fun `a session is not a failure, and a failure says why`() {
        val session = EndpointBeat.from(1, report(0, "handed to a session"), true, null, null, null, null, null, emptyList())
        assertEquals(BeatListening.SESSION, session.listening)
        assertNull(session.cannotListen)
        assertNull(session.levelP50Dbfs, "no frames, no levels")
        val failed = EndpointBeat.from(1, report(0, "the recorder could not be opened"), false, null, null, null, null, null, emptyList())
        assertEquals("the recorder could not be opened", failed.cannotListen)
    }

    @Test
    fun `levels are nearest-rank percentiles in dBFS, silence clamped`() {
        val s = ListenerSupervisor()
        s.onPipelineStarted(0)
        // 100 frames at RMS 10^(-k/20) for k = 1..100: levels -1..-100 dBFS.
        for (k in 1..100) s.onFrame(0, Math.pow(10.0, -k / 20.0))
        val r = s.report()
        assertEquals(-51.0, r.levelP50Dbfs!!, 1e-9)
        assertEquals(-6.0, r.levelP95Dbfs!!, 1e-9)
        // report() starts a new window: one silent frame, both at the floor.
        s.onFrame(1, 0.0)
        val silent = s.report()
        assertEquals(ListenerSupervisor.SILENCE_DBFS, silent.levelP50Dbfs)
        assertEquals(ListenerSupervisor.SILENCE_DBFS, silent.levelP95Dbfs)
        assertNull(s.report().levelP95Dbfs, "an empty window has no levels")
    }
}

class PowerLogTest {
    @Test
    fun `at most one sample a minute, for at most a day`() {
        val log = PowerLog()
        for (s in 0L..300L step 10) log.record(PowerSample(T0.plusSeconds(s), 80, ChargingState.ON_BATTERY))
        assertEquals(listOf(0L, 60L, 120L, 180L, 240L, 300L), log.snapshot().map { it.at.epochSecond - T0.epochSecond })
        val day = PowerLog()
        for (m in 0L until 2000L) day.record(PowerSample(T0.plusSeconds(m * 60), 80, ChargingState.ON_BATTERY))
        assertEquals(PowerLog.MAX_SAMPLES, day.size)
        val first = day.snapshot().first().at
        assertEquals(T0.plusSeconds((2000L - 1440L) * 60), first)
    }

    @Test
    fun `only delivered samples are forgotten`() {
        val log = PowerLog()
        val a = PowerSample(T0, 80, ChargingState.ON_BATTERY)
        val b = PowerSample(T0.plusSeconds(60), 79, ChargingState.ON_BATTERY)
        log.record(a)
        log.record(b)
        val sent = log.snapshot()
        val c = PowerSample(T0.plusSeconds(120), 78, ChargingState.ON_BATTERY)
        log.record(c)
        log.delivered(sent)
        assertEquals(listOf(c), log.snapshot())
    }
}

class HeartbeatSenderTest {
    private val signer = JcaDeviceSigner.generate()
    private val hubs = mutableListOf<BeatHub>()

    private fun hub() = BeatHub("ep-1", signer.publicKey).also { hubs += it }

    @AfterTest
    fun close() = hubs.forEach { it.close() }

    private fun beat(pct: Int = 80, charging: ChargingState = ChargingState.HELD_BY_CAP) =
        EndpointBeat(600, BeatListening.ON, 1500, batteryPct = pct, charging = charging, chargeCapped = charging == ChargingState.HELD_BY_CAP)

    @Test
    fun `a beat is signed as the endpoint and accepted`() {
        val h = hub()
        val s = HeartbeatSender(HubConfig.parse(h.origin), signer, "ep-1")
        assertEquals(BeatResult.Accepted("v7"), s.send(beat()))
        assertEquals(1, h.beats.size)
        assertEquals("held_by_cap", h.beats[0]["charging"])
        assertNull(h.beats[0]["powerLog"])
    }

    @Test
    fun `while the hub is unreachable the power log fills, and the first beat back carries it once`() {
        // A hub that is gone: its port is closed (not kept for teardown).
        val h = BeatHub("ep-1", signer.publicKey)
        val origin = h.origin
        h.close()
        var now = T0
        val s = HeartbeatSender(HubConfig.parse(origin), signer, "ep-1", clock = { now })
        for (minute in 0 until 5) {
            now = T0.plusSeconds(minute * 60L)
            val r = s.send(beat(80 - minute, ChargingState.ON_BATTERY))
            assertEquals(PairingFailure.UNREACHABLE, assertIs<BeatResult.Refused>(r).failure)
        }
        assertEquals(5, s.powerLog.size)
        // The hub is back (a new one at another port stands for it).
        val back = hub()
        val s2 = HeartbeatSender(HubConfig.parse(back.origin), signer, "ep-1", powerLog = s.powerLog, clock = { now })
        assertIs<BeatResult.Accepted>(s2.send(beat(75, ChargingState.ON_BATTERY)))
        val log = back.beats[0]["powerLog"] as List<*>
        assertEquals(5, log.size)
        assertEquals(listOf(80.0, 79.0, 78.0, 77.0, 76.0), log.map { (it as Map<*, *>)["batteryPct"] })
        assertEquals(0, s2.powerLog.size)
        assertIs<BeatResult.Accepted>(s2.send(beat(75, ChargingState.ON_BATTERY)))
        assertNull(back.beats[1]["powerLog"], "sent once")
    }

    @Test
    fun `an unpaired endpoint is refused and keeps nothing for later`() {
        val h = hub()
        h.paired = false
        val s = HeartbeatSender(HubConfig.parse(h.origin), signer, "ep-1")
        assertEquals(BeatResult.Refused(PairingFailure.UNAUTHORIZED, 401), s.send(beat(70, ChargingState.ON_BATTERY)))
        assertEquals(0, s.powerLog.size, "a hub that answers is reachable")
    }

    @Test
    fun `another key's beat does not verify`() {
        val h = hub()
        val s = HeartbeatSender(HubConfig.parse(h.origin), JcaDeviceSigner.generate(), "ep-1")
        assertEquals(BeatResult.Refused(PairingFailure.UNAUTHORIZED, 401), s.send(beat()))
        assertTrue(h.beats.isEmpty())
    }
}
