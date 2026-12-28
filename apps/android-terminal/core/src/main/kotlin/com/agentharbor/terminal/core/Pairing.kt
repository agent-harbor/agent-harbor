// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Pairing with a hub given by URL, and the signature on every later request
// (specs/Voice-Apps.md § Pairing and signed requests; specs/REST-Service/API.md
// "Voice endpoints"). The wire format is the hub's, crates/ah-voice-endpoint:
// the same pairing code, the same signed bytes, base64url without padding.
// Plain Kotlin and java.* only, so it runs on the JVM tests and on Android.

package com.agentharbor.terminal.core

import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.nio.ByteBuffer
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.MessageDigest
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.Signature
import java.security.spec.PKCS8EncodedKeySpec
import java.time.Instant
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.util.Base64
import java.util.Locale
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/** base64url without padding: the form keys, nonces and signatures take on the wire. */
object B64 {
    fun encode(bytes: ByteArray): String = Base64.getUrlEncoder().withoutPadding().encodeToString(bytes)

    /** Exactly [size] bytes, or null. */
    fun decode(text: String, size: Int): ByteArray? {
        val bytes = try {
            Base64.getUrlDecoder().decode(text.trim())
        } catch (e: IllegalArgumentException) {
            return null
        }
        return if (bytes.size == size) bytes else null
    }
}

private fun lengthPrefixed(fields: List<ByteArray>): ByteArray {
    val out = ByteBuffer.allocate(fields.sumOf { 8 + it.size })
    for (f in fields) {
        out.putLong(f.size.toLong())
        out.put(f)
    }
    return out.array()
}

/**
 * The 6-digit pairing code (Voice-Apps § Pairing, step 3): HMAC-SHA256 keyed
 * with [LABEL] over the length-prefixed device key, both nonces and the
 * pairing id; the first four bytes, big-endian, mod 10^6.
 */
object PairingCode {
    const val LABEL = "AH/voice-endpoint/pairing/code/v1"

    fun derive(deviceKey: ByteArray, endpointNonce: ByteArray, hubNonce: ByteArray, pairingId: String): String {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(LABEL.toByteArray(), "HmacSHA256"))
        val digest = mac.doFinal(lengthPrefixed(listOf(deviceKey, endpointNonce, hubNonce, pairingId.toByteArray())))
        val n = ByteBuffer.wrap(digest, 0, 4).int.toLong() and 0xffffffffL
        // Locale.ROOT: a device locale must not change the digits.
        return String.format(Locale.ROOT, "%06d", n % 1_000_000)
    }
}

/**
 * The endpoint's Ed25519 device key (Voice-Apps § Pairing, step 1). The key
 * never leaves the device: the Android layer keeps it in the Android Keystore
 * where the phone has Ed25519 there, otherwise in an app-private file.
 */
interface DeviceSigner {
    /** The raw 32-byte public key. */
    val publicKey: ByteArray

    /** A 64-byte Ed25519 signature over [message]. */
    fun sign(message: ByteArray): ByteArray

    /**
     * A context signature, as the hub's `ProvenanceSigner::sign_context`:
     * the domain `AH/context/v1`, then the length-prefixed label and context.
     */
    fun signContext(label: String, context: ByteArray): ByteArray =
        sign(CONTEXT_DOMAIN + lengthPrefixed(listOf(label.toByteArray(), context)))

    companion object {
        val CONTEXT_DOMAIN = "AH/context/v1".toByteArray()
    }
}

/** A [DeviceSigner] on the JCA's Ed25519 (Java 15 and later, and Android where its provider has Ed25519). */
class JcaDeviceSigner private constructor(private val key: PrivateKey, override val publicKey: ByteArray) : DeviceSigner {
    override fun sign(message: ByteArray): ByteArray {
        val s = Signature.getInstance("Ed25519")
        s.initSign(key)
        s.update(message)
        return s.sign()
    }

    companion object {
        // DER prefixes of an Ed25519 PKCS#8 private key and X.509 public key (RFC 8410).
        private val PKCS8_PREFIX = hex("302e020100300506032b657004220420")
        private val SPKI_PREFIX = hex("302a300506032b6570032100")

        fun generate(random: SecureRandom = SecureRandom()): JcaDeviceSigner {
            val seed = ByteArray(32).also { random.nextBytes(it) }
            return fromSeed(seed)
        }

        /** From the 32-byte private seed: how the key is stored and reloaded. */
        fun fromSeed(seed: ByteArray): JcaDeviceSigner {
            require(seed.size == 32) { "an Ed25519 seed is 32 bytes" }
            val key = KeyFactory.getInstance("Ed25519").generatePrivate(PKCS8EncodedKeySpec(PKCS8_PREFIX + seed))
            // The JCA has no public-key derivation from a seed, so a key pair
            // generator is handed the same 32 bytes and its public half kept.
            val gen = KeyPairGenerator.getInstance("Ed25519")
            gen.initialize(255, FixedSeed(seed))
            val pair = gen.generateKeyPair()
            val spki = pair.public.encoded
            check(spki.size == 44 && spki.copyOfRange(0, 12).contentEquals(SPKI_PREFIX)) { "unexpected Ed25519 public key encoding" }
            return JcaDeviceSigner(key, spki.copyOfRange(12, 44))
        }

        /** The X.509 encoding of a raw public key, for verifying with the JCA. */
        fun spki(raw: ByteArray): ByteArray = SPKI_PREFIX + raw

        private fun hex(s: String) = ByteArray(s.length / 2) { s.substring(it * 2, it * 2 + 2).toInt(16).toByte() }
    }

    /** Hands the key pair generator exactly the seed, so the pair matches [key]. */
    private class FixedSeed(private val seed: ByteArray) : SecureRandom() {
        override fun nextBytes(bytes: ByteArray) {
            require(bytes.size == seed.size) { "Ed25519 asks for a 32-byte seed" }
            seed.copyInto(bytes)
        }
    }
}

/** The four headers every signed endpoint request carries (Voice-Apps § Pairing, step 6). */
data class SignedHeaders(val endpoint: String, val timestamp: String, val nonce: String, val signature: String) {
    fun pairs(): List<Pair<String, String>> = listOf(
        HEADER_ENDPOINT to endpoint,
        HEADER_TIMESTAMP to timestamp,
        HEADER_NONCE to nonce,
        HEADER_SIGNATURE to signature,
    )

    companion object {
        const val HEADER_ENDPOINT = "X-AH-Endpoint"
        const val HEADER_TIMESTAMP = "X-AH-Timestamp"
        const val HEADER_NONCE = "X-AH-Nonce"
        const val HEADER_SIGNATURE = "X-AH-Signature"
    }
}

object RequestSigning {
    const val LABEL = "AH/voice-endpoint/request/v1"

    private val TIMESTAMP = DateTimeFormatter.ofPattern("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'").withZone(ZoneOffset.UTC)

    fun timestamp(at: Instant): String = TIMESTAMP.format(at)

    /** The signed context: endpoint, method (upper case), path and query, timestamp, nonce, SHA-256 of the body. */
    fun context(endpoint: String, method: String, pathAndQuery: String, timestamp: String, nonce: String, body: ByteArray): ByteArray =
        lengthPrefixed(
            listOf(
                endpoint.toByteArray(),
                method.uppercase().toByteArray(),
                pathAndQuery.toByteArray(),
                timestamp.toByteArray(),
                nonce.toByteArray(),
                MessageDigest.getInstance("SHA-256").digest(body),
            ),
        )

    fun sign(
        signer: DeviceSigner,
        endpoint: String,
        method: String,
        pathAndQuery: String,
        body: ByteArray,
        at: Instant,
        nonce: String,
    ): SignedHeaders {
        val ts = timestamp(at)
        val sig = signer.signContext(LABEL, context(endpoint, method, pathAndQuery, ts, nonce, body))
        return SignedHeaders(endpoint, ts, nonce, B64.encode(sig))
    }
}

enum class SurfaceScreen(val wire: String) { NONE("none"), SMALL("small"), DESKTOP("desktop"), LARGE("large") }

/**
 * The surface an endpoint declares at pairing (Voice-Channel.md § Surface
 * capabilities), always with `kind = "endpoint"`.
 */
data class EndpointSurface(val mic: Boolean, val speaker: Boolean, val screen: SurfaceScreen, val shared: Boolean) {
    fun toJson(): String =
        "{\"kind\":\"endpoint\",\"mic\":$mic,\"speaker\":$speaker,\"screen\":\"${screen.wire}\",\"shared\":$shared}"

    companion object {
        /** A phone terminal: microphone, speaker and a small screen. */
        fun phone(shared: Boolean) = EndpointSurface(mic = true, speaker = true, screen = SurfaceScreen.SMALL, shared = shared)
    }
}

/** A pairing the hub accepted and that waits for the user's confirmation. */
data class PendingPairing(
    val pairingId: String,
    /** The code the terminal shows (or reads out) for the user to type on a trusted device. */
    val code: String,
    val expiresAt: String,
)

sealed class PairingOutcome {
    object Pending : PairingOutcome()
    data class Paired(val endpointId: String) : PairingOutcome()
    object Cancelled : PairingOutcome()
}

/** Why a pairing call failed, from the hub's status (specs/REST-Service/API.md "Voice endpoints"). */
/**
 * Why the hub refused. [UNPAIRED] is the one refusal that makes the terminal
 * pair again: a 401 whose `code` is `not_paired` (Voice-Apps § Pairing and
 * signed requests, "Why a signed request was refused", Proposed). Every other
 * 401 (`malformed`, `stale`, `bad_signature`, `replayed`, or a hub that gives
 * no code) is [UNAUTHORIZED]: refused, and the terminal keeps its endpoint id.
 * A 500 (a hub that cannot read its registry) is never a reason to pair again.
 */
enum class PairingFailure { ALREADY_PAIRED, TOO_MANY_WAITING, INVALID, UNAUTHORIZED, UNPAIRED, NOT_SERVED, UNREACHABLE, PROTOCOL }

/** The refusal a hub's answer of [status] with [body] means. */
internal fun refusalOf(status: Int, body: String): PairingFailure = when (status) {
    409 -> PairingFailure.ALREADY_PAIRED
    429 -> PairingFailure.TOO_MANY_WAITING
    422 -> PairingFailure.INVALID
    401 -> if (answerField(body, "code") == NOT_PAIRED_CODE) PairingFailure.UNPAIRED else PairingFailure.UNAUTHORIZED
    404 -> PairingFailure.NOT_SERVED
    else -> PairingFailure.PROTOCOL
}

/** The `code` of the one 401 that means the id that signed is not paired. */
const val NOT_PAIRED_CODE = "not_paired"

internal fun answerField(body: String, name: String): String? =
    (runCatching { MiniJson.parse(body) }.getOrNull() as? Map<*, *>)?.get(name) as? String

class PairingException(val failure: PairingFailure, message: String, cause: Throwable? = null) : Exception(message, cause)

/** The HTTP the client needs; [UrlConnectionHttp] on the device, a real socket in the tests too. */
interface HubHttp {
    data class Response(val status: Int, val body: String)

    fun send(method: String, url: String, headers: List<Pair<String, String>>, body: ByteArray?): Response
}

class UrlConnectionHttp(private val timeoutMs: Int = 10_000) : HubHttp {
    override fun send(method: String, url: String, headers: List<Pair<String, String>>, body: ByteArray?): HubHttp.Response {
        val c = URI(url).toURL().openConnection() as HttpURLConnection
        try {
            c.requestMethod = method
            c.connectTimeout = timeoutMs
            c.readTimeout = timeoutMs
            c.instanceFollowRedirects = false
            c.useCaches = false
            for ((k, v) in headers) c.setRequestProperty(k, v)
            if (body != null) {
                c.doOutput = true
                c.setRequestProperty("Content-Type", "application/json")
                // No streaming mode: in it, the JDK's HttpURLConnection treats a 401 as an
                // authentication retry it cannot make and drops the answer, so the `code` that says
                // `not_paired` would never be read (Android's own implementation was not checked).
                // The bodies are small; buffering them costs nothing.
                c.outputStream.use { it.write(body) }
            }
            val status = c.responseCode
            val stream = if (status >= 400) c.errorStream else c.inputStream
            val text = stream?.use { it.readBytes().toString(Charsets.UTF_8) } ?: ""
            return HubHttp.Response(status, text)
        } finally {
            c.disconnect()
        }
    }
}

/**
 * The terminal's side of pairing (Voice-Apps § Pairing and signed requests,
 * steps 2, 3 and 5), against the hub the user gave by URL.
 */
class PairingClient(
    private val hub: HubConfig,
    private val signer: DeviceSigner,
    private val http: HubHttp = UrlConnectionHttp(),
    private val clock: () -> Instant = Instant::now,
    private val random: SecureRandom = SecureRandom(),
) {
    /** Step 2 and 3: ask the hub, and derive the code to show. */
    fun start(deviceName: String, surface: EndpointSurface): PendingPairing {
        val nonce = ByteArray(32).also { random.nextBytes(it) }
        val body = buildString {
            append("{\"deviceName\":").append(MiniJson.quote(deviceName))
            append(",\"publicKey\":\"").append(B64.encode(signer.publicKey)).append('"')
            append(",\"surface\":").append(surface.toJson())
            append(",\"nonce\":\"").append(B64.encode(nonce)).append("\"}")
        }.toByteArray()
        val r = call("POST", PAIRINGS_PATH, emptyList(), body)
        if (r.status != 201) throw failure(r)
        val o = parseObject(r.body)
        val pairingId = o.string("pairingId")
        val hubNonce = B64.decode(o.string("hubNonce"), 32)
            ?: throw PairingException(PairingFailure.PROTOCOL, "hubNonce is not 32 bytes")
        return PendingPairing(pairingId, PairingCode.derive(signer.publicKey, nonce, hubNonce, pairingId), o.string("expiresAt"))
    }

    /**
     * Step 5: the pairing's state, signed with the device key. Before the
     * pairing is decided the terminal signs as its pairing id; once it knows
     * its endpoint id it signs as that, so the hub answers after it forgot
     * the pairing and refuses at once when the endpoint was unpaired.
     */
    fun status(pairingId: String, endpointId: String? = null): PairingOutcome {
        val path = "$PAIRINGS_PATH/$pairingId"
        val signed = signedHeaders(endpointId ?: pairingId, "GET", path, ByteArray(0))
        val r = call("GET", path, signed.pairs(), null)
        if (r.status != 200) throw failure(r)
        val o = parseObject(r.body)
        return when (val state = o.string("state")) {
            "pending" -> PairingOutcome.Pending
            "paired" -> PairingOutcome.Paired(o.string("endpointId"))
            "cancelled" -> PairingOutcome.Cancelled
            else -> throw PairingException(PairingFailure.PROTOCOL, "unknown pairing state $state")
        }
    }

    /** The signature headers of one request, with a fresh 16-byte nonce. */
    fun signedHeaders(endpoint: String, method: String, pathAndQuery: String, body: ByteArray): SignedHeaders {
        val nonce = B64.encode(ByteArray(16).also { random.nextBytes(it) })
        return RequestSigning.sign(signer, endpoint, method, pathAndQuery, body, clock(), nonce)
    }

    private fun call(method: String, path: String, headers: List<Pair<String, String>>, body: ByteArray?): HubHttp.Response =
        try {
            http.send(method, hub.origin + path, headers, body)
        } catch (e: IOException) {
            // An unreachable hub: the terminal keeps no queue (Voice-Apps § The rolling buffer).
            throw PairingException(PairingFailure.UNREACHABLE, "the hub at ${hub.origin} is unreachable", e)
        }

    private fun failure(r: HubHttp.Response): PairingException {
        val kind = refusalOf(r.status, r.body)
        val message = answerField(r.body, "error")
        return PairingException(kind, "hub answered ${r.status}: ${message ?: "no reason given"}")
    }

    private fun parseObject(text: String): Map<*, *> =
        runCatching { MiniJson.parse(text) }.getOrNull() as? Map<*, *>
            ?: throw PairingException(PairingFailure.PROTOCOL, "the hub's answer is not a JSON object")

    private fun Map<*, *>.string(name: String): String =
        this[name] as? String ?: throw PairingException(PairingFailure.PROTOCOL, "the hub's answer has no $name")

    companion object {
        const val PAIRINGS_PATH = "/api/v1/voice/endpoints/pairings"
    }
}

/**
 * Just enough JSON for the hub's small answers: objects, arrays, strings,
 * numbers, booleans and null. Numbers are read as Double.
 */
object MiniJson {
    fun quote(s: String): String = buildString {
        append('"')
        for (ch in s) {
            when {
                ch == '"' -> append("\\\"")
                ch == '\\' -> append("\\\\")
                ch < ' ' -> append(String.format(Locale.ROOT, "\\u%04x", ch.code))
                else -> append(ch)
            }
        }
        append('"')
    }

    fun parse(text: String): Any? {
        val p = Parser(text)
        val v = p.value()
        p.ws()
        require(p.i == text.length) { "trailing characters at ${p.i}" }
        return v
    }

    private class Parser(val s: String) {
        var i = 0

        fun ws() {
            while (i < s.length && s[i] in " \t\r\n") i++
        }

        fun value(): Any? {
            ws()
            require(i < s.length) { "unexpected end" }
            return when (s[i]) {
                '{' -> obj()
                '[' -> arr()
                '"' -> str()
                't' -> lit("true", true)
                'f' -> lit("false", false)
                'n' -> lit("null", null)
                else -> num()
            }
        }

        fun lit(word: String, v: Any?): Any? {
            require(s.startsWith(word, i)) { "bad literal at $i" }
            i += word.length
            return v
        }

        fun num(): Double {
            val start = i
            while (i < s.length && s[i] in "+-0123456789.eE") i++
            return s.substring(start, i).toDoubleOrNull() ?: throw IllegalArgumentException("bad number at $start")
        }

        fun str(): String {
            i++
            val b = StringBuilder()
            while (true) {
                require(i < s.length) { "unterminated string" }
                val c = s[i++]
                when (c) {
                    '"' -> return b.toString()
                    '\\' -> {
                        require(i < s.length) { "unterminated escape" }
                        when (val e = s[i++]) {
                            '"', '\\', '/' -> b.append(e)
                            'b' -> b.append('\b')
                            'f' -> b.append('\u000c')
                            'n' -> b.append('\n')
                            'r' -> b.append('\r')
                            't' -> b.append('\t')
                            'u' -> {
                                require(i + 4 <= s.length) { "short \\u escape" }
                                b.append(s.substring(i, i + 4).toInt(16).toChar())
                                i += 4
                            }
                            else -> throw IllegalArgumentException("bad escape \\$e")
                        }
                    }
                    else -> b.append(c)
                }
            }
        }

        fun obj(): Map<String, Any?> {
            i++
            val m = LinkedHashMap<String, Any?>()
            ws()
            if (i < s.length && s[i] == '}') { i++; return m }
            while (true) {
                ws()
                require(i < s.length && s[i] == '"') { "expected a key at $i" }
                val k = str()
                ws()
                require(i < s.length && s[i] == ':') { "expected ':' at $i" }
                i++
                m[k] = value()
                ws()
                require(i < s.length) { "unterminated object" }
                when (s[i++]) {
                    ',' -> continue
                    '}' -> return m
                    else -> throw IllegalArgumentException("expected ',' or '}' at ${i - 1}")
                }
            }
        }

        fun arr(): List<Any?> {
            i++
            val l = ArrayList<Any?>()
            ws()
            if (i < s.length && s[i] == ']') { i++; return l }
            while (true) {
                l.add(value())
                ws()
                require(i < s.length) { "unterminated array" }
                when (s[i++]) {
                    ',' -> continue
                    ']' -> return l
                    else -> throw IllegalArgumentException("expected ',' or ']' at ${i - 1}")
                }
            }
        }
    }
}
