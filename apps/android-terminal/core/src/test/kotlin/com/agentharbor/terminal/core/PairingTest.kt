// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal.core

// Tests of pairing with a hub given by URL (specs/Voice-Apps.md § Pairing and
// signed requests; plan PHN-T1).
//
// The client talks real HTTP over a real loopback socket to a FIXTURE HUB in
// this file. Why a fixture and not the hub: the hub is the Rust ah-rest-server,
// whose build is a heavy step that a JVM unit run must not need, and these
// tests must run without a network or a daemon. The fixture is written from the
// spec, independently of the client: it derives the code with its own HMAC and
// verifies signatures with the JCA's Ed25519 verifier. Agreement with the real
// hub is pinned by vectors: the pairing code's known vector is the hub's own
// (crates/ah-voice-endpoint/src/code.rs, KNOWN_VECTOR), and the signature
// vectors were computed with an independent RFC 8032 reference implementation
// in Python over the hub's documented signed bytes (request.rs `context`,
// ah-vault-crypto `context_message`).

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.nio.ByteBuffer
import java.security.KeyFactory
import java.security.MessageDigest
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import java.time.Duration
import java.time.Instant
import java.util.Locale
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue

private const val VECTOR_SEED_BYTE: Byte = 7
private const val VECTOR_PUBLIC_KEY = "6kpsY-KcUgq-9VB7Ey7F-ZVHdq6-vnuSQh7qaRRG0iw"
private const val VECTOR_SIG_GET =
    "Ceze2ezOwM4KdolXdUyNO5rbIibhs4YD0pIVbQFeDvh_AMzU-sLp1Tv1LR_Q17QJhVA3Nc8zDz_eFxQ5iJ2GDw"
private const val VECTOR_SIG_POST =
    "NHCHspwfhVIaLW3v2ib7f31znhLHkvDwoittWvhYTt1Uleh_jcaivyOkyXPhppIXlDYntfKApjrBteKLWK39BQ"
private const val VECTOR_TS = "2026-12-12T12:00:00.000Z"

class PairingVectorTest {
    @Test
    fun `the pairing code is the hub's known vector`() {
        val code = PairingCode.derive(ByteArray(32) { 1 }, ByteArray(32) { 2 }, ByteArray(32) { 3 }, "p-1")
        assertEquals("142801", code)
    }

    @Test
    fun `the pairing code keeps leading zeros and ignores the device locale`() {
        val saved = Locale.getDefault()
        try {
            Locale.setDefault(Locale.forLanguageTag("ar-EG"))
            val code = PairingCode.derive(ByteArray(32) { 1 }, ByteArray(32) { 2 }, ByteArray(32) { 3 }, "p-1")
            assertEquals("142801", code)
        } finally {
            Locale.setDefault(saved)
        }
        for (i in 0 until 200) {
            val c = PairingCode.derive(ByteArray(32) { i.toByte() }, ByteArray(32), ByteArray(32), "p-$i")
            assertTrue(c.length == 6 && c.all { it in '0'..'9' }, c)
        }
    }

    @Test
    fun `a seed gives the reference public key`() {
        val signer = JcaDeviceSigner.fromSeed(ByteArray(32) { VECTOR_SEED_BYTE })
        assertEquals(VECTOR_PUBLIC_KEY, B64.encode(signer.publicKey))
    }

    @Test
    fun `a signed request matches the reference signature`() {
        val signer = JcaDeviceSigner.fromSeed(ByteArray(32) { VECTOR_SEED_BYTE })
        // The method is signed upper-cased, as the hub verifies it.
        val get = RequestSigning.sign(
            signer, "p-1", "get", "/api/v1/voice/endpoints/pairings/p-1", ByteArray(0),
            Instant.parse("2026-12-12T12:00:00Z"), "bm9uY2U",
        )
        assertEquals(SignedHeaders("p-1", VECTOR_TS, "bm9uY2U", VECTOR_SIG_GET), get)
        val post = RequestSigning.sign(
            signer, "ep-1", "POST", "/api/v1/voice/endpoints/ep-1/heartbeat?x=1", "{\"a\":1}".toByteArray(),
            Instant.parse("2026-12-12T12:00:00Z"), "bm9uY2U",
        )
        assertEquals(VECTOR_SIG_POST, post.signature)
    }

    @Test
    fun `timestamps are RFC 3339 in UTC with milliseconds`() {
        assertEquals("2026-12-12T12:00:00.000Z", RequestSigning.timestamp(Instant.parse("2026-12-12T12:00:00Z")))
        assertEquals("2026-12-12T12:00:00.123Z", RequestSigning.timestamp(Instant.parse("2026-12-12T12:00:00.123456Z")))
    }

    @Test
    fun `base64url has no padding and decodes only the expected length`() {
        val b = ByteArray(32) { it.toByte() }
        assertTrue('=' !in B64.encode(b))
        assertTrue(B64.decode(B64.encode(b), 32)!!.contentEquals(b))
        assertEquals(null, B64.decode(B64.encode(b), 31))
        assertEquals(null, B64.decode("not base64!", 32))
    }

    @Test
    fun `the surface declares an endpoint`() {
        val s = MiniJson.parse(EndpointSurface.phone(shared = true).toJson()) as Map<*, *>
        assertEquals(mapOf("kind" to "endpoint", "mic" to true, "speaker" to true, "screen" to "small", "shared" to true), s)
    }

    @Test
    fun `the JSON reader reads the hub's answers and refuses junk`() {
        assertEquals(
            mapOf("state" to "paired", "endpointId" to "ep-1", "n" to 1.5, "a" to listOf(true, null)),
            MiniJson.parse(" {\"state\":\"paired\",\"endpointId\":\"ep-\\u0031\",\"n\":1.5,\"a\":[true,null]} "),
        )
        for (bad in listOf("", "{", "{\"a\"}", "{\"a\":1,}", "[1,", "\"open", "{} x")) {
            assertFailsWith<IllegalArgumentException>(bad) { MiniJson.parse(bad) }
        }
        assertEquals("\"a\\\"b\\\\c\\u000a\"", MiniJson.quote("a\"b\\c\n"))
    }
}

/**
 * A hub's pairing routes, from the spec: `POST /api/v1/voice/endpoints/pairings`
 * and the signed `GET .../pairings/{id}`, plus [confirm], which stands for the
 * user typing the code on a trusted device.
 */
/** A hub on loopback with the pairing routes and the heartbeat route, for the client and link tests. */
internal class FixtureHub(var now: () -> Instant = Instant::now) : AutoCloseable {
    private class Waiting(
        val publicKey: ByteArray,
        val code: String,
        var state: String = "pending",
        var endpointId: String? = null,
        var wrong: Int = 0,
    )

    private val server: HttpServer = HttpServer.create(InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0)
    private val pairings = LinkedHashMap<String, Waiting>()
    private val paired = HashMap<String, ByteArray>()
    private val seenNonces = HashMap<String, MutableSet<String>>()
    private var next = 0
    val requests = mutableListOf<String>()
    var lastStartBody: Map<*, *>? = null

    /** The heartbeat bodies the hub accepted, by endpoint id. */
    val beats = mutableListOf<Pair<String, Map<*, *>>>()

    /** While set, a heartbeat is refused as `not_paired` although its key is still pinned (a restored database, a forged answer). */
    @Volatile
    var claimNotPaired = false

    /** While set, the hub cannot read its registry: a heartbeat gets 500. */
    @Volatile
    var registryFault = false

    val origin: String get() = "http://127.0.0.1:${server.address.port}"

    init {
        server.createContext("/") { ex -> synchronized(this) { handle(ex) } }
        server.start()
    }

    override fun close() = server.stop(0)

    fun codeOf(pairingId: String) = pairings.getValue(pairingId).code

    /** The user types [code] on a trusted device. Returns the HTTP status the hub's confirm route gives. */
    @Synchronized
    fun confirm(pairingId: String, code: String): Int {
        val p = pairings[pairingId] ?: return 404
        if (p.state != "pending") return 410
        if (code != p.code) {
            p.wrong++
            if (p.wrong >= 3) p.state = "cancelled"
            return 422
        }
        val id = "ep-${++next}"
        p.state = "paired"
        p.endpointId = id
        paired[id] = p.publicKey
        return 201
    }

    /** The hub forgets every waiting pairing (a restart that kept only the paired keys). */
    @Synchronized
    fun forgetWaiting() {
        pairings.entries.removeIf { it.value.state == "pending" }
    }

    @Synchronized
    fun unpair(endpointId: String) {
        paired.remove(endpointId)
    }

    private fun handle(ex: HttpExchange) {
        val path = ex.requestURI.rawPath + (ex.requestURI.rawQuery?.let { "?$it" } ?: "")
        requests += "${ex.requestMethod} $path"
        val body = ex.requestBody.readBytes()
        val base = "/api/v1/voice/endpoints/pairings"
        val beat = Regex("/api/v1/voice/endpoints/(ep-[0-9]+)/heartbeat")
        val (status, answer) = when {
            ex.requestMethod == "POST" && path == base -> start(body)
            ex.requestMethod == "GET" && path.startsWith("$base/") -> status(ex, path, path.removePrefix("$base/"), body)
            ex.requestMethod == "POST" && beat.matches(path) -> heartbeat(ex, path, beat.matchEntire(path)!!.groupValues[1], body)
            else -> 404 to "{\"error\":\"no such route\"}"
        }
        val bytes = answer.toByteArray()
        ex.responseHeaders.add("Content-Type", "application/json")
        ex.sendResponseHeaders(status, bytes.size.toLong())
        ex.responseBody.use { it.write(bytes) }
    }

    private fun start(body: ByteArray): Pair<Int, String> {
        val o = runCatching { MiniJson.parse(body.toString(Charsets.UTF_8)) as Map<*, *> }.getOrNull()
            ?: return 422 to "{\"error\":\"invalid body\"}"
        lastStartBody = o
        if (o.keys != setOf("deviceName", "publicKey", "surface", "nonce")) return 422 to "{\"error\":\"unknown or missing field\"}"
        val key = B64.decode(o["publicKey"] as? String ?: "", 32) ?: return 422 to "{\"error\":\"publicKey\"}"
        val nonce = B64.decode(o["nonce"] as? String ?: "", 32) ?: return 422 to "{\"error\":\"nonce\"}"
        val surface = o["surface"] as? Map<*, *> ?: return 422 to "{\"error\":\"surface\"}"
        if (surface["kind"] != "endpoint") return 422 to "{\"error\":\"surface.kind\"}"
        if (paired.values.any { it.contentEquals(key) }) return 409 to "{\"error\":\"this key is already paired\"}"
        if (pairings.values.count { it.state == "pending" } >= 5) {
            return 429 to "{\"error\":\"too many pairings are waiting from this address\"}"
        }
        val id = "pr-${++next}"
        val hubNonce = ByteArray(32) { (it * 31 + next).toByte() }
        pairings[id] = Waiting(key, fixtureCode(key, nonce, hubNonce, id))
        val expires = now().plus(Duration.ofMinutes(5))
        return 201 to "{\"pairingId\":\"$id\",\"hubNonce\":\"${B64.encode(hubNonce)}\",\"expiresAt\":\"$expires\"}"
    }

    private fun heartbeat(ex: HttpExchange, path: String, endpointId: String, body: ByteArray): Pair<Int, String> {
        if (registryFault) return 500 to "{\"error\":\"the registry cannot be read\"}"
        authorize(ex, path, endpointId, paired[endpointId], body)?.let { return it }
        if (claimNotPaired) return 401 to "{\"error\":\"the key is not paired\",\"code\":\"not_paired\"}"
        val o = runCatching { MiniJson.parse(body.toString(Charsets.UTF_8)) as Map<*, *> }.getOrNull()
            ?: return 422 to "{\"error\":\"invalid body\"}"
        beats += endpointId to o
        return 200 to "{\"configVersion\":\"v1\"}"
    }

    /**
     * The checks of a signed request, in the spec's order (Voice-Apps § Pairing
     * and signed requests, "Why a signed request was refused"); null when it
     * passes. [pathId] is the id the path names, when it names the signer.
     */
    private fun authorize(ex: HttpExchange, path: String, pathId: String?, key: ByteArray?, body: ByteArray): Pair<Int, String>? {
        val h = { name: String -> ex.requestHeaders.getFirst(name) }
        val endpoint = h("X-AH-Endpoint")
        val ts = h("X-AH-Timestamp")
        val nonce = h("X-AH-Nonce")
        val sig = h("X-AH-Signature")?.let { B64.decode(it, 64) }
        if (endpoint == null || ts == null || nonce == null || sig == null) return 401 to "{\"error\":\"malformed\",\"code\":\"malformed\"}"
        val at = runCatching { Instant.parse(ts) }.getOrNull() ?: return 401 to "{\"error\":\"malformed\",\"code\":\"malformed\"}"
        if (Duration.between(at, now()).abs() > Duration.ofSeconds(60)) return 401 to "{\"error\":\"stale\",\"code\":\"stale\"}"
        if (pathId != null && endpoint != pathId) return 401 to "{\"error\":\"the id that signed is not the path's\",\"code\":\"bad_signature\"}"
        key ?: return 401 to "{\"error\":\"the key is not paired\",\"code\":\"not_paired\"}"
        if (!fixtureVerify(key, endpoint, ex.requestMethod, path, ts, nonce, body, sig)) return 401 to "{\"error\":\"bad signature\",\"code\":\"bad_signature\"}"
        if (!seenNonces.getOrPut(endpoint) { mutableSetOf() }.add(nonce)) return 401 to "{\"error\":\"replayed\",\"code\":\"replayed\"}"
        return null
    }

    private fun status(ex: HttpExchange, path: String, pairingId: String, body: ByteArray): Pair<Int, String> {
        // The pairing route lets the terminal sign as its pairing id or, once paired, as its endpoint id,
        // so the path does not name the signer here.
        val endpoint = ex.requestHeaders.getFirst("X-AH-Endpoint") ?: ""
        val key = if (endpoint.startsWith("ep-")) paired[endpoint] else pairings[pairingId]?.takeIf { endpoint == pairingId }?.publicKey
        authorize(ex, path, null, key, body)?.let { return it }
        if (endpoint.startsWith("ep-")) return 200 to "{\"state\":\"paired\",\"endpointId\":\"$endpoint\"}"
        val p = pairings.getValue(pairingId)
        return 200 to (p.endpointId?.let { "{\"state\":\"${p.state}\",\"endpointId\":\"$it\"}" } ?: "{\"state\":\"${p.state}\"}")
    }

    companion object {
        private fun lp(fields: List<ByteArray>): ByteArray {
            val b = ByteBuffer.allocate(fields.sumOf { 8 + it.size })
            fields.forEach { b.putLong(it.size.toLong()).put(it) }
            return b.array()
        }

        fun fixtureCode(key: ByteArray, endpointNonce: ByteArray, hubNonce: ByteArray, id: String): String {
            val mac = Mac.getInstance("HmacSHA256")
            mac.init(SecretKeySpec("AH/voice-endpoint/pairing/code/v1".toByteArray(), "HmacSHA256"))
            val d = mac.doFinal(lp(listOf(key, endpointNonce, hubNonce, id.toByteArray())))
            val n = ((d[0].toLong() and 0xff) shl 24) or ((d[1].toLong() and 0xff) shl 16) or
                ((d[2].toLong() and 0xff) shl 8) or (d[3].toLong() and 0xff)
            return (n % 1_000_000).toString().padStart(6, '0')
        }

        fun fixtureVerify(
            key: ByteArray, endpoint: String, method: String, path: String, ts: String, nonce: String,
            body: ByteArray, sig: ByteArray,
        ): Boolean {
            val ctx = lp(
                listOf(
                    endpoint.toByteArray(), method.uppercase().toByteArray(), path.toByteArray(), ts.toByteArray(),
                    nonce.toByteArray(), MessageDigest.getInstance("SHA-256").digest(body),
                ),
            )
            val msg = "AH/context/v1".toByteArray() + lp(listOf("AH/voice-endpoint/request/v1".toByteArray(), ctx))
            val pub = KeyFactory.getInstance("Ed25519")
                .generatePublic(X509EncodedKeySpec(byteArrayOf(0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00) + key))
            val v = Signature.getInstance("Ed25519")
            v.initVerify(pub)
            v.update(msg)
            return v.verify(sig)
        }
    }
}

class PairingClientTest {
    private val hubs = mutableListOf<FixtureHub>()

    private fun hub(): FixtureHub = FixtureHub().also { hubs += it }

    @AfterTest
    fun closeHubs() = hubs.forEach { it.close() }

    private fun client(h: FixtureHub, signer: DeviceSigner = JcaDeviceSigner.generate(), clock: () -> Instant = Instant::now) =
        PairingClient(HubConfig.parse(h.origin), signer, clock = clock)

    @Test
    fun `pairing shows the hub's code and ends paired once the user types it`() {
        val h = hub()
        val signer = JcaDeviceSigner.generate()
        val c = client(h, signer)
        val p = c.start("kitchen-phone", EndpointSurface.phone(shared = true))
        assertEquals(h.codeOf(p.pairingId), p.code)
        val sent = h.lastStartBody!!
        assertEquals("kitchen-phone", sent["deviceName"])
        assertEquals(B64.encode(signer.publicKey), sent["publicKey"])
        assertEquals("endpoint", (sent["surface"] as Map<*, *>)["kind"])

        assertEquals(PairingOutcome.Pending, c.status(p.pairingId))
        assertEquals(201, h.confirm(p.pairingId, p.code))
        val paired = c.status(p.pairingId)
        assertIs<PairingOutcome.Paired>(paired)
        // Once paired, the terminal signs as its endpoint id.
        assertEquals(paired, c.status(p.pairingId, paired.endpointId))
    }

    @Test
    fun `a device the user cannot see shows a different code`() {
        val h = hub()
        val a = client(h).start("a", EndpointSurface.phone(shared = false))
        val b = client(h).start("b", EndpointSurface.phone(shared = false))
        assertNotEquals(a.code, b.code)
        assertEquals(422, h.confirm(a.pairingId, b.code))
    }

    @Test
    fun `three wrong codes cancel the pairing`() {
        val h = hub()
        val c = client(h)
        val p = c.start("hall", EndpointSurface.phone(shared = true))
        val wrong = if (p.code == "000000") "000001" else "000000"
        repeat(3) { assertEquals(422, h.confirm(p.pairingId, wrong)) }
        assertEquals(PairingOutcome.Cancelled, c.status(p.pairingId))
        assertEquals(410, h.confirm(p.pairingId, p.code))
    }

    @Test
    fun `the hub's refusals are told apart`() {
        val h = hub()
        val signer = JcaDeviceSigner.generate()
        val c = client(h, signer)
        val p = c.start("one", EndpointSurface.phone(shared = true))
        h.confirm(p.pairingId, p.code)
        val again = assertFailsWith<PairingException> { c.start("one", EndpointSurface.phone(shared = true)) }
        assertEquals(PairingFailure.ALREADY_PAIRED, again.failure)

        repeat(5) { client(h).start("w$it", EndpointSurface.phone(shared = true)) }
        val sixth = assertFailsWith<PairingException> { client(h).start("w6", EndpointSurface.phone(shared = true)) }
        assertEquals(PairingFailure.TOO_MANY_WAITING, sixth.failure)
    }

    @Test
    fun `an unpaired endpoint is refused at once`() {
        val h = hub()
        val c = client(h)
        val p = c.start("den", EndpointSurface.phone(shared = true))
        h.confirm(p.pairingId, p.code)
        val id = (c.status(p.pairingId) as PairingOutcome.Paired).endpointId
        h.unpair(id)
        val e = assertFailsWith<PairingException> { c.status(p.pairingId, id) }
        assertEquals(PairingFailure.UNPAIRED, e.failure)
    }

    @Test
    fun `the hub refuses another key, a stale clock and a replayed request`() {
        val h = hub()
        val p = client(h).start("x", EndpointSurface.phone(shared = true))

        // Another device's key asking about this pairing.
        val impostor = assertFailsWith<PairingException> { client(h).status(p.pairingId) }
        assertEquals(PairingFailure.UNAUTHORIZED, impostor.failure)

        // A clock 61 s off the hub's.
        val signer = JcaDeviceSigner.generate()
        val q = client(h, signer).start("y", EndpointSurface.phone(shared = true))
        val skewed = client(h, signer) { Instant.now().minusSeconds(61) }
        assertEquals(PairingFailure.UNAUTHORIZED, assertFailsWith<PairingException> { skewed.status(q.pairingId) }.failure)
        val inWindow = client(h, signer) { Instant.now().minusSeconds(50) }
        assertEquals(PairingOutcome.Pending, inWindow.status(q.pairingId))

        // The same signed headers sent twice.
        val c = client(h, signer)
        val path = "${PairingClient.PAIRINGS_PATH}/${q.pairingId}"
        val headers = c.signedHeaders(q.pairingId, "GET", path, ByteArray(0)).pairs()
        val http = UrlConnectionHttp()
        assertEquals(200, http.send("GET", h.origin + path, headers, null).status)
        assertEquals(401, http.send("GET", h.origin + path, headers, null).status)
    }

    @Test
    fun `the client pairs with the hub it is given`() {
        val first = hub()
        val second = hub()
        val p = client(second).start("bedroom", EndpointSurface.phone(shared = false))
        assertEquals(second.codeOf(p.pairingId), p.code)
        assertEquals(listOf("POST ${PairingClient.PAIRINGS_PATH}"), second.requests)
        assertTrue(first.requests.isEmpty())
    }

    @Test
    fun `an unreachable hub is reported, not queued`() {
        val port = ServerSocket(0, 1, InetAddress.getLoopbackAddress()).use { it.localPort }
        val c = PairingClient(HubConfig.parse("http://127.0.0.1:$port"), JcaDeviceSigner.generate())
        val e = assertFailsWith<PairingException> { c.start("z", EndpointSurface.phone(shared = true)) }
        assertEquals(PairingFailure.UNREACHABLE, e.failure)
    }

    @Test
    fun `the answer of a refused POST is read, so a 401 says why`() {
        val server = HttpServer.create(InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0)
        server.createContext("/") { ex ->
            ex.requestBody.readBytes()
            val b = "{\"error\":\"the key is not paired\",\"code\":\"not_paired\"}".toByteArray()
            ex.sendResponseHeaders(401, b.size.toLong())
            ex.responseBody.use { it.write(b) }
        }
        server.start()
        try {
            val r = UrlConnectionHttp(timeoutMs = 2_000)
                .send("POST", "http://127.0.0.1:${server.address.port}/x", emptyList(), "{}".toByteArray())
            assertEquals(401, r.status)
            assertEquals(PairingFailure.UNPAIRED, refusalOf(r.status, r.body), r.body)
        } finally {
            server.stop(0)
        }
    }
}
