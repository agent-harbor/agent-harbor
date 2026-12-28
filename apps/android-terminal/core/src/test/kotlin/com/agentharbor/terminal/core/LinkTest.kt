// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

import java.net.ConnectException
import java.time.Duration
import java.time.Instant
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

private val L0: Instant = Instant.parse("2026-12-25T09:00:00Z")

private class MemoryStore(override var endpointId: String? = null) : LinkStore

/** The real loopback transport, which fails to connect while [down] is set, as an unreachable hub does. */
private class SwitchableHttp(private val real: HubHttp = UrlConnectionHttp(timeoutMs = 2_000)) : HubHttp {
    var down = false

    override fun send(method: String, url: String, headers: List<Pair<String, String>>, body: ByteArray?): HubHttp.Response {
        if (down) throw ConnectException("connection refused")
        return real.send(method, url, headers, body)
    }
}

private fun beat(batteryPct: Int? = 80, charging: ChargingState? = ChargingState.ON_BATTERY) = EndpointBeat(
    uptimeSecs = 100, listening = BeatListening.ON, frames = 1500,
    batteryPct = batteryPct, charging = charging,
)

class CadenceTest {
    @Test
    fun `a beat every 30 s from the last one, and a stall sends one beat, not a burst`() {
        val c = Cadence(Duration.ofSeconds(30), L0)
        assertTrue(c.due(L0))
        assertFalse(c.due(L0.plusSeconds(29)))
        assertTrue(c.due(L0.plusSeconds(30)))
        // A loop that stalled for 4.5 minutes fires once when it wakes ...
        assertTrue(c.due(L0.plusSeconds(300)))
        assertFalse(c.due(L0.plusSeconds(301)))
        // ... and counts the next beat from then.
        assertFalse(c.due(L0.plusSeconds(329)))
        assertTrue(c.due(L0.plusSeconds(330)))
    }
}

class TerminalLinkTest {
    private val hubs = mutableListOf<FixtureHub>()
    private var now: Instant = L0

    @AfterTest
    fun closeHubs() = hubs.forEach { it.close() }

    private fun hub(): FixtureHub = FixtureHub { now }.also { hubs += it }

    private fun link(
        h: FixtureHub,
        store: LinkStore = MemoryStore(),
        http: HubHttp = UrlConnectionHttp(timeoutMs = 2_000),
        signer: DeviceSigner = JcaDeviceSigner.generate(),
        refusal: String? = null,
        keys: () -> DeviceSigner = { signer },
    ) = TerminalLink(
        hub = HubConfig.parse(h.origin), hubRefusal = refusal, signer = keys, store = store,
        deviceName = "kitchen-phone", surface = EndpointSurface.phone(shared = true), http = http, clock = { now },
    )

    private fun advance(secs: Long) {
        now = now.plusSeconds(secs)
    }

    /** Pairs [l] with [h] as a user would, and returns the endpoint id. */
    private fun pair(h: FixtureHub, l: TerminalLink): String {
        val p = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        assertEquals(201, h.confirm(p.pairingId, p.code))
        advance(5)
        return assertIs<LinkState.Paired>(l.tick { beat() }.state).endpointId
    }

    @Test
    fun `an unpaired terminal shows the hub's code and beats to the hub once paired`() {
        val h = hub()
        val store = MemoryStore()
        val l = link(h, store)
        assertEquals(LinkState.Connecting, l.state)
        val p = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        assertEquals(h.codeOf(p.pairingId), p.code)
        advance(5)
        assertEquals(p, l.tick { beat() }.state, "still pending: the same code")
        assertEquals(201, h.confirm(p.pairingId, p.code))
        advance(5)
        val paired = assertIs<LinkState.Paired>(l.tick { beat() }.state)
        assertEquals(paired.endpointId, store.endpointId)
        assertTrue(h.beats.isEmpty(), "no beat goes to the hub before the pairing")
        advance(20)
        val sent = assertIs<LinkState.Paired>(l.tick { beat() }.state)
        assertEquals(BeatResult.Accepted("v1"), sent.lastBeat)
        assertEquals(listOf(paired.endpointId), h.beats.map { it.first })
    }

    @Test
    fun `the pairing is asked about every 5 s, one request a tick`() {
        val h = hub()
        val l = link(h)
        l.tick { beat() }
        assertEquals(1, h.requests.size)
        advance(4)
        l.tick { beat() }
        assertEquals(1, h.requests.size, "not before 5 s")
        advance(1)
        l.tick { beat() }
        assertEquals(2, h.requests.size)
        assertTrue(h.requests.last().startsWith("GET "), h.requests.last())
    }

    @Test
    fun `listening does not wait for pairing, every beat is logged while unpaired`() {
        val h = hub()
        val l = link(h)
        assertNotNull(l.tick { beat() }.beat)
        advance(15)
        assertNull(l.tick { beat() }.beat)
        advance(15)
        assertNotNull(l.tick { beat() }.beat)
        assertTrue(h.beats.isEmpty())
    }

    @Test
    fun `a cancelled pairing starts a new one with a new code`() {
        val h = hub()
        val l = link(h)
        val first = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        repeat(3) { h.confirm(first.pairingId, if (first.code == "000000") "111111" else "000000") }
        advance(5)
        val second = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        assertNotEquals(first.pairingId, second.pairingId)
        assertEquals(h.codeOf(second.pairingId), second.code)
    }

    @Test
    fun `an expired pairing starts a new one`() {
        val h = hub()
        val l = link(h)
        val first = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        advance(Duration.ofMinutes(5).seconds)
        val second = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        assertNotEquals(first.pairingId, second.pairingId)
    }

    @Test
    fun `an unreachable hub keeps the endpoint id and the next beat carries the power log`() {
        val h = hub()
        val store = MemoryStore()
        val http = SwitchableHttp()
        val l = link(h, store, http)
        val id = pair(h, l)
        advance(30)
        http.down = true
        assertEquals(LinkState.Unreachable(paired = true), l.tick { beat() }.state)
        assertEquals(id, store.endpointId)
        assertEquals(1, l.powerLog.size)
        advance(30)
        http.down = false
        assertIs<LinkState.Paired>(l.tick { beat(batteryPct = 79) }.state)
        val log = h.beats.last().second["powerLog"] as List<*>
        assertEquals(1, log.size)
        assertEquals(0, l.powerLog.size)
    }

    @Test
    fun `a not_paired terminal pairs again with the same key, keeping its old id until the new one is paired`() {
        val h = hub()
        val store = MemoryStore()
        val signer = JcaDeviceSigner.generate()
        val l = link(h, store, signer = signer)
        val old = pair(h, l)
        h.unpair(old)
        advance(30)
        assertEquals(LinkState.Connecting, l.tick { beat() }.state)
        assertEquals(old, store.endpointId, "the old id stays until the new pairing is paired")
        advance(5)
        val again = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        assertEquals(h.codeOf(again.pairingId), again.code)
        assertEquals(B64.encode(signer.publicKey), h.lastStartBody!!["publicKey"], "the same key")
        assertEquals(old, store.endpointId)
        assertEquals(201, h.confirm(again.pairingId, again.code))
        advance(5)
        val paired = assertIs<LinkState.Paired>(l.tick { beat() }.state)
        assertNotEquals(old, paired.endpointId)
        assertEquals(paired.endpointId, store.endpointId)
        advance(30)
        l.tick { beat() }
        assertEquals(paired.endpointId, h.beats.last().first, "the next beat is the new id's")
    }

    @Test
    fun `a wrong not_paired cannot lock the terminal out - on a 409 it goes back to its old id`() {
        val h = hub()
        val store = MemoryStore()
        val l = link(h, store)
        val old = pair(h, l)
        // The hub answers not_paired, but the key is still pinned (a restored database, a forged answer).
        h.claimNotPaired = true
        advance(30)
        assertEquals(LinkState.Connecting, l.tick { beat() }.state)
        advance(5)
        // The new pairing is refused with 409 (the key is already paired): back to the old id.
        assertEquals(LinkState.Paired(old), l.tick { beat() }.state)
        assertEquals(old, store.endpointId)
        h.claimNotPaired = false
        advance(30)
        assertEquals(LinkState.Paired(old, BeatResult.Accepted("v1")), l.tick { beat() }.state)
        assertEquals(old, h.beats.last().first)
    }

    @Test
    fun `a hub fault never makes the terminal pair again`() {
        val h = hub()
        val store = MemoryStore()
        val l = link(h, store)
        val id = pair(h, l)
        h.registryFault = true
        advance(30)
        val refused = assertIs<LinkState.Refused>(l.tick { beat() }.state)
        assertTrue("500" in refused.message, refused.message)
        advance(30)
        l.tick { beat() }
        assertEquals(id, store.endpointId)
        assertEquals(1, h.requests.count { it == "POST /api/v1/voice/endpoints/pairings" }, "no second pairing")
    }

    @Test
    fun `a hub that forgot the waiting pairing gets a new one`() {
        val h = hub()
        val l = link(h)
        val first = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        h.forgetWaiting()
        advance(5)
        assertEquals(LinkState.Connecting, l.tick { beat() }.state)
        advance(5)
        val second = assertIs<LinkState.Pairing>(l.tick { beat() }.state)
        assertNotEquals(first.pairingId, second.pairingId)
    }

    @Test
    fun `any other refusal keeps the endpoint id and says why`() {
        val h = hub()
        val store = MemoryStore()
        val l = link(h, store)
        val id = pair(h, l)
        // A clock 2 minutes off: the hub refuses as stale, with no "unpaired" reason.
        advance(30)
        h.now = { now.plusSeconds(120) }
        val refused = assertIs<LinkState.Refused>(l.tick { beat() }.state)
        assertEquals(id, refused.endpointId)
        assertTrue("401" in refused.message, refused.message)
        assertEquals(id, store.endpointId)
        advance(30)
        assertIs<LinkState.Refused>(l.tick { beat() }.state)
        assertEquals(1, h.requests.count { it == "POST /api/v1/voice/endpoints/pairings" }, "no second pairing")
        // The clock is right again: the same endpoint id beats.
        h.now = { now }
        advance(30)
        assertIs<LinkState.Paired>(l.tick { beat() }.state)
    }

    @Test
    fun `the not_paired code is the only one that re-pairs`() {
        assertEquals(PairingFailure.UNPAIRED, refusalOf(401, "{\"error\":\"x\",\"code\":\"not_paired\"}"))
        for (code in listOf("malformed", "stale", "bad_signature", "replayed")) {
            assertEquals(PairingFailure.UNAUTHORIZED, refusalOf(401, "{\"error\":\"x\",\"code\":\"$code\"}"), code)
        }
        assertEquals(PairingFailure.UNAUTHORIZED, refusalOf(401, "{\"error\":\"the key is not paired\"}"), "no code")
        assertEquals(PairingFailure.UNAUTHORIZED, refusalOf(401, "not json"))
        assertEquals(PairingFailure.INVALID, refusalOf(422, "{\"code\":\"not_paired\"}"))
        assertEquals(PairingFailure.PROTOCOL, refusalOf(500, "{\"code\":\"not_paired\"}"), "a fault is never not_paired")
    }

    @Test
    fun `a plain-http hub is refused, beats are only logged and the hub is never asked`() {
        val h = hub()
        val l = link(h, refusal = "the hub's URL is plain http")
        val step = l.tick { beat() }
        assertEquals(LinkState.HubRefused("the hub's URL is plain http"), step.state)
        assertNotNull(step.beat)
        assertTrue(h.requests.isEmpty())
    }

    @Test
    fun `a key that cannot be used is reported and the hub is never asked`() {
        val h = hub()
        val l = link(h, keys = { throw KeyUnavailable("the endpoint key is lost") })
        assertEquals(LinkState.KeyUnavailable("the endpoint key is lost"), l.tick { beat() }.state)
        assertTrue(h.requests.isEmpty())
    }
}
